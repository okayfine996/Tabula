//! Finds the tables and columns that SQL refers to, and what each column can belong to.
//!
//! This only reads the text. `studio::assistant::review` compares the result with the database.
//! A name whose origin is not certain carries a [`Doubt`], so that it is never called missing.
use std::{
    collections::{HashMap, HashSet},
    ops::{ControlFlow, Range},
    ptr,
};

use sqlparser::{
    ast::{
        AccessExpr, Assignment, AssignmentTarget, ConflictTarget, CreateTable, Delete, Expr,
        FromTable, Function, FunctionArg, FunctionArgExpr, FunctionArguments, Ident, Insert,
        JoinConstraint, JoinOperator, ObjectName, OnConflictAction, OnInsert, OrderBy, Query,
        Select, SelectItem, SelectItemQualifiedWildcardKind, SetExpr, Statement, TableAlias,
        TableFactor, TableObject, TableWithJoins, Update, UpdateTableFromKind, Visit, Visitor,
    },
    parser::ParserError,
    tokenizer::Location,
};

use super::{parse::parse, scan};
use crate::{config::connection::DatabaseKind as Db, engine::NameRules};

/// Longer SQL is not read.
const MAX_BYTES: usize = 64 * 1024;
const MAX_DEPTH: usize = 64;

/// Why it is not certain what a name means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Doubt {
    /// The SQL cannot be read.
    Syntax,
    /// It is too long, or nested too deeply.
    TooLong,
    /// Statements of this kind are not read, or an earlier one can change the tables.
    Statement,
    /// It can come from a subquery, a `WITH` query, a function or an alias.
    Derived,
    /// A name with many parts, or a part of a value.
    Path,
}

/// A name as it is written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Name {
    pub text: String,
    pub quoted: bool,
}

impl Name {
    fn new(ident: &Ident) -> Self {
        Self {
            text: ident.value.clone(),
            quoted: ident.quote_style.is_some(),
        }
    }

    /// The form in which two names of this engine are the same if they are equal.
    pub fn folded(&self, kind: &Db) -> String {
        match (kind.rules().lexical.quoted_case, self.quoted) {
            (true, true) => self.text.clone(),
            // These engines leave other letters as they are.
            (true, false) => self.text.to_ascii_lowercase(),
            (false, _) => self.text.to_lowercase(),
        }
    }

    /// Whether it means the object that the catalog calls `listed`.
    pub fn means(&self, listed: &str, kind: &Db) -> bool {
        if kind.rules().lexical.quoted_case {
            self.folded(kind) == listed
        } else {
            self.folded(kind) == listed.to_lowercase()
        }
    }
}

#[derive(Clone, Debug)]
pub struct TableRef {
    pub range: Range<usize>,
    pub schema: Option<Name>,
    pub name: Name,
    pub doubt: Option<Doubt>,
}

#[derive(Clone, Debug)]
pub struct ColumnRef {
    pub range: Range<usize>,
    /// The name with its qualifier, as it is written.
    pub label: String,
    pub name: Name,
    /// The positions of the tables that it can belong to.
    pub tables: Vec<usize>,
    /// Why it can exist although none of the tables has it.
    pub doubt: Option<Doubt>,
}

#[derive(Debug, Default)]
pub struct Names {
    pub tables: Vec<TableRef>,
    pub columns: Vec<ColumnRef>,
    /// How many statements are not read.
    pub skipped: usize,
}

/// Reads the names in one or more statements. `schema` is the one that a name without a schema
/// means.
///
/// # Errors
/// Returns why the text cannot be read.
pub fn resolve(
    sql: &str,
    kind: &Db,
    rules: &'static NameRules,
    schema: &str,
) -> Result<Names, Doubt> {
    if sql.len() > MAX_BYTES {
        return Err(Doubt::TooLong);
    }
    if kind.rules().lexical.executable_comments && sql.contains("/*!") {
        return Err(Doubt::Syntax);
    }
    let items = scan(sql, kind).map_err(|_| Doubt::Syntax)?;
    let places = items
        .into_iter()
        .map(|item| (item.start, item.bytes))
        .collect::<HashMap<_, _>>();
    let statements =
        parse(sql, kind.engine().parser(), MAX_DEPTH).map_err(|error| match error {
            ParserError::RecursionLimitExceeded => Doubt::TooLong,
            _ => Doubt::Syntax,
        })?;
    let mut resolver = Resolver::new(kind, rules, schema);
    for statement in &statements {
        resolver.statement(statement);
    }
    resolver.finish(&places)
}

/// Columns projected directly from one physical table. Used only to suggest
/// an alignment key for fetched results. Aliases, expressions, joins and
/// derived tables never establish the identity of a row.
#[derive(Clone, Debug)]
pub(crate) struct Projection {
    pub(crate) table: Name,
    pub(crate) schema: Option<Name>,
    fields: Vec<Name>,
    all: bool,
}

impl Projection {
    pub(crate) fn read(sql: &str, kind: &Db) -> Option<Self> {
        if sql.len() > MAX_BYTES
            || kind.engine().editor().names.is_none()
            || (kind.rules().lexical.executable_comments && sql.contains("/*!"))
        {
            return None;
        }
        let statements = parse(sql, kind.engine().parser(), MAX_DEPTH).ok()?;
        let [Statement::Query(query)] = statements.as_slice() else {
            return None;
        };
        let SetExpr::Select(select) = query.body.as_ref() else {
            return None;
        };
        let [source] = select.from.as_slice() else {
            return None;
        };
        let TableFactor::Table {
            name,
            alias,
            args: None,
            ..
        } = &source.relation
        else {
            return None;
        };
        if query.with.is_some()
            || !source.joins.is_empty()
            || alias.as_ref().is_some_and(|a| !a.columns.is_empty())
        {
            return None;
        }
        let names = idents(name)?;
        let (table, schema) = match names.as_slice() {
            [table] => (Name::new(table), None),
            [ns, table] => (Name::new(table), Some(Name::new(ns))),
            _ => return None,
        };
        let mut projected = Self {
            table,
            schema,
            fields: vec![],
            all: false,
        };
        for item in &select.projection {
            match item {
                SelectItem::Wildcard(extra)
                | SelectItem::QualifiedWildcard(
                    SelectItemQualifiedWildcardKind::ObjectName(_),
                    extra,
                ) if *extra == Default::default() => projected.all = true,
                SelectItem::UnnamedExpr(Expr::Identifier(field)) => {
                    projected.fields.push(Name::new(field))
                }
                SelectItem::UnnamedExpr(Expr::CompoundIdentifier(parts)) if parts.len() == 2 => {
                    projected.fields.push(Name::new(parts.last()?));
                }
                _ => {}
            }
        }
        Some(projected)
    }

    pub(crate) fn includes(&self, field: &str, kind: &Db) -> bool {
        self.all || self.fields.iter().any(|name| name.means(field, kind))
    }
}

/// What is known about the columns of a source.
#[derive(Clone, Debug)]
enum Columns {
    /// The position in [`Names::tables`].
    Table(usize),
    /// A table that this SQL creates.
    Created(Vec<Name>),
    /// Only these are certain.
    Partial(Vec<Name>),
    /// The columns of `USING (…) AS alias`. They need the alias.
    Joined(Vec<Name>),
}

#[derive(Clone, Debug)]
struct Origin {
    alias: Name,
    columns: Columns,
}

/// What the expressions of one statement or `SELECT` can refer to.
#[derive(Clone, Debug, Default)]
struct Scope {
    origins: Vec<Origin>,
    aliases: Vec<Name>,
    /// The `SELECT` has expressions without an alias, which the engine names itself.
    unnamed: bool,
    /// Where an alias of the `SELECT` can be used.
    alias_places: HashSet<Location>,
    aliases_everywhere: bool,
    doubt: Option<Doubt>,
}

#[derive(Debug)]
enum Frame {
    Query {
        with: Vec<(Name, Vec<Name>)>,
        /// How many of them are complete.
        done: usize,
        recursive: bool,
        /// It cannot use what stands next to it.
        hides: bool,
        doubt: Option<Doubt>,
        /// The scopes that `ORDER BY` can use.
        tail: Vec<Scope>,
    },
    Scope(Scope),
}

/// A table that this SQL creates.
#[derive(Debug)]
struct New {
    /// `None` stands for the schema that needs no name.
    schema: Option<Name>,
    name: Name,
    columns: Vec<Name>,
    /// It has no other columns.
    complete: bool,
}

struct Resolver<'a> {
    kind: &'a Db,
    rules: &'static NameRules,
    schema: &'a str,
    frames: Vec<Frame>,
    tables: Vec<(Location, TableRef)>,
    columns: Vec<(Location, ColumnRef)>,
    skipped: usize,
    created: Vec<New>,
    /// Relations that were read together with their scope.
    seen: HashSet<Location>,
    /// Words that look like columns and are none.
    ignored: HashSet<Location>,
    /// Queries that cannot use the scope around them. They are only compared by address.
    hiding: Vec<*const Query>,
    /// Queries whose names can also mean something else.
    doubtful: Vec<*const Query>,
    /// An earlier statement can have changed the tables.
    changed: bool,
}

fn idents(name: &ObjectName) -> Option<Vec<&Ident>> {
    let parts = name.0.iter().map(|part| part.as_ident());
    parts.collect::<Option<Vec<_>>>().filter(|p| !p.is_empty())
}

fn listed(words: &[&str], name: &Name) -> bool {
    let mut words = words.iter();
    words.any(|word| name.text.eq_ignore_ascii_case(word))
}

fn constraint(operator: &JoinOperator) -> Option<&JoinConstraint> {
    match operator {
        JoinOperator::Join(constraint)
        | JoinOperator::Inner(constraint)
        | JoinOperator::Left(constraint)
        | JoinOperator::LeftOuter(constraint)
        | JoinOperator::Right(constraint)
        | JoinOperator::RightOuter(constraint)
        | JoinOperator::FullOuter(constraint)
        | JoinOperator::CrossJoin(constraint) => Some(constraint),
        _ => None,
    }
}

fn alias_columns(alias: &TableAlias) -> Vec<Name> {
    alias.columns.iter().map(|c| Name::new(&c.name)).collect()
}

/// The places of all single names, to know where an alias can be used.
#[derive(Default)]
struct Places(HashSet<Location>);

impl Visitor for Places {
    type Break = ();

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
        if let Expr::Identifier(ident) = expr {
            self.0.insert(ident.span.start);
        }
        ControlFlow::Continue(())
    }
}

impl<'a> Resolver<'a> {
    fn new(kind: &'a Db, rules: &'static NameRules, schema: &'a str) -> Self {
        Self {
            kind,
            rules,
            schema,
            frames: Vec::new(),
            tables: Vec::new(),
            columns: Vec::new(),
            skipped: 0,
            created: Vec::new(),
            seen: HashSet::new(),
            ignored: HashSet::new(),
            hiding: Vec::new(),
            doubtful: Vec::new(),
            changed: false,
        }
    }

    fn finish(self, places: &HashMap<Location, Range<usize>>) -> Result<Names, Doubt> {
        let find = |at: &Location| places.get(at).cloned().ok_or(Doubt::Syntax);
        Ok(Names {
            tables: self
                .tables
                .into_iter()
                .map(|(at, table)| {
                    Ok(TableRef {
                        range: find(&at)?,
                        ..table
                    })
                })
                .collect::<Result<_, Doubt>>()?,
            columns: self
                .columns
                .into_iter()
                .map(|(at, column)| {
                    Ok(ColumnRef {
                        range: find(&at)?,
                        ..column
                    })
                })
                .collect::<Result<_, Doubt>>()?,
            skipped: self.skipped,
        })
    }

    fn statement(&mut self, statement: &Statement) {
        match statement {
            Statement::Query(_)
            | Statement::Insert(_)
            | Statement::Update(_)
            | Statement::Delete(_) => {
                let _ = statement.visit(self);
            }
            Statement::Explain { statement, .. } => self.statement(statement),
            Statement::StartTransaction { .. }
            | Statement::Commit { .. }
            | Statement::Rollback { .. }
            | Statement::Savepoint { .. }
            | Statement::ReleaseSavepoint { .. } => {}
            Statement::CreateTable(table) => self.create(table),
            _ => {
                self.skipped += 1;
                self.changed = true;
            }
        }
    }

    /// The names inside of a definition are not read, but the new table is known.
    fn create(&mut self, table: &CreateTable) {
        self.skipped += 1;
        if let Some(query) = &table.query {
            let _ = query.visit(self);
        }
        // A table that was there before can have other columns.
        let complete = !table.if_not_exists
            && table.query.is_none()
            && table.like.is_none()
            && table.clone.is_none()
            && table.inherits.is_none()
            && table.partition_of.is_none()
            && !table.columns.is_empty();
        let columns = table.columns.iter().map(|c| Name::new(&c.name)).collect();
        match idents(&table.name).as_deref() {
            Some(parts) => self.add(parts, columns, complete),
            None => self.changed = true,
        }
    }

    fn add(&mut self, parts: &[&Ident], columns: Vec<Name>, complete: bool) {
        let (schema, name) = match parts {
            [name] => (None, name),
            [schema, name] => (self.other_schema(&Name::new(schema)), name),
            _ => {
                self.changed = true;
                return;
            }
        };
        self.created.push(New {
            schema,
            name: Name::new(name),
            columns,
            complete,
        });
    }

    /// The schema, unless a name without a schema means the same. Temporary tables need none.
    fn other_schema(&self, schema: &Name) -> Option<Name> {
        let folded = schema.folded(self.kind);
        let own = schema.means(self.schema, self.kind) || folded == "temp" || folded == "pg_temp";
        (!own).then(|| schema.clone())
    }

    /// The table of this SQL that a name means.
    fn new_table(&self, schema: Option<&Name>, name: &Name) -> Option<&New> {
        let schema = schema.and_then(|schema| self.other_schema(schema));
        self.created.iter().rev().find(|new| {
            let same = match (&new.schema, &schema) {
                (None, None) => true,
                (Some(a), Some(b)) => self.same(a, b),
                _ => false,
            };
            same && self.same(&new.name, name)
        })
    }

    fn same(&self, a: &Name, b: &Name) -> bool {
        a.folded(self.kind) == b.folded(self.kind)
    }

    /// The scopes that the current position can use, from the inside.
    fn visible(&self) -> Vec<&Scope> {
        let mut scopes = Vec::new();
        let mut hidden = false;
        for frame in self.frames.iter().rev() {
            match frame {
                Frame::Query { hides, .. } => hidden |= hides,
                Frame::Scope(_) if hidden => hidden = false,
                Frame::Scope(scope) => scopes.push(scope),
            }
        }
        scopes
    }

    fn doubt(&self) -> Option<Doubt> {
        let queries = self.frames.iter().find_map(|frame| match frame {
            Frame::Query { doubt, .. } => *doubt,
            Frame::Scope(_) => None,
        });
        queries.or_else(|| self.visible().iter().find_map(|scope| scope.doubt))
    }

    fn push_column(
        &mut self,
        ident: &Ident,
        label: String,
        tables: Vec<usize>,
        doubt: Option<Doubt>,
    ) {
        let column = ColumnRef {
            range: 0..0,
            label,
            name: Name::new(ident),
            tables,
            doubt: doubt.or(self.changed.then_some(Doubt::Statement)),
        };
        self.columns.push((ident.span.start, column));
    }

    /// Finds what a column without a qualifier can belong to.
    fn column(&mut self, ident: &Ident) {
        let name = Name::new(ident);
        let mut doubt = self.doubt();
        let mut tables = Vec::new();
        let mut any = false;
        let scopes = self.visible();
        let origins = scopes.iter().flat_map(|scope| &scope.origins);
        for origin in origins {
            any |= matches!(origin.columns, Columns::Table(_) | Columns::Created(_));
            match &origin.columns {
                Columns::Joined(_) => {}
                Columns::Table(table) => tables.push(*table),
                Columns::Created(columns) | Columns::Partial(columns) => {
                    if columns.iter().any(|column| self.same(column, &name)) {
                        return;
                    }
                    if matches!(origin.columns, Columns::Partial(_)) {
                        doubt = doubt.or(Some(Doubt::Derived));
                    }
                }
            }
            if self.same(&origin.alias, &name) {
                if self.rules.whole_rows {
                    return;
                }
                doubt = doubt.or(Some(Doubt::Derived));
            }
        }
        for scope in &scopes {
            if scope.aliases.iter().any(|alias| self.same(alias, &name)) {
                if scope.aliases_everywhere || scope.alias_places.contains(&ident.span.start) {
                    return;
                }
                doubt = doubt.or(Some(Doubt::Derived));
            }
            // PostgreSQL has short names such as `count`. Others use the text of the expression.
            if scope.unnamed
                && (name.quoted || self.rules.implicit_names)
                && (scope.aliases_everywhere || scope.alias_places.contains(&ident.span.start))
            {
                doubt = doubt.or(Some(Doubt::Derived));
            }
        }
        if (any && self.hidden(&name)) || (!name.quoted && listed(self.rules.words, &name)) {
            return;
        }
        if self.rules.quoted_text && ident.quote_style == Some('"') {
            doubt = doubt.or(Some(Doubt::Derived));
        }
        self.push_column(ident, name.text, tables, doubt);
    }

    /// Whether every table has this column without listing it.
    fn hidden(&self, name: &Name) -> bool {
        listed(self.rules.hidden_columns, name)
    }

    /// Finds the source that a qualifier means.
    fn origin(&self, qualifier: &Name) -> Option<&Origin> {
        let scopes = self.visible();
        let mut origins = scopes.into_iter().flat_map(|scope| &scope.origins);
        origins.find(|origin| self.same(&origin.alias, qualifier))
    }

    fn qualified(&mut self, qualifier: &Ident, ident: &Ident) {
        let owner = Name::new(qualifier);
        let name = Name::new(ident);
        let label = format!("{}.{}", owner.text, name.text);
        let columns = self.origin(&owner).map(|origin| origin.columns.clone());
        let (tables, doubt) = match columns {
            Some(Columns::Table(_) | Columns::Created(_)) if self.hidden(&name) => return,
            Some(Columns::Table(table)) => (vec![table], None),
            Some(
                Columns::Created(columns) | Columns::Partial(columns) | Columns::Joined(columns),
            ) if columns.iter().any(|column| self.same(column, &name)) => {
                return;
            }
            Some(Columns::Created(_) | Columns::Joined(_)) => (Vec::new(), None),
            Some(Columns::Partial(_)) => (Vec::new(), Some(Doubt::Derived)),
            None => (Vec::new(), self.unknown_qualifier(&owner)),
        };
        self.push_column(ident, label, tables, doubt);
    }

    /// `old`, `new` and `excluded` are rows in some statements.
    fn unknown_qualifier(&self, qualifier: &Name) -> Option<Doubt> {
        let row = ["old", "new", "excluded"].contains(&qualifier.text.to_lowercase().as_str());
        self.doubt().or(row.then_some(Doubt::Derived))
    }

    fn wildcard(&mut self, name: &ObjectName) {
        let Some(parts) = idents(name) else { return };
        let [qualifier] = parts.as_slice() else {
            return;
        };
        let owner = Name::new(qualifier);
        if self.origin(&owner).is_none() {
            let doubt = self.unknown_qualifier(&owner);
            self.push_column(qualifier, format!("{}.*", owner.text), Vec::new(), doubt);
        }
    }

    /// A column that is named as part of a clause, such as in `USING (id)`.
    fn listed(&mut self, name: &ObjectName) {
        match idents(name).as_deref() {
            Some([column]) => self.column(column),
            Some([table, column]) => self.qualified(table, column),
            _ => {}
        }
    }

    /// A column of the table that a statement writes to.
    fn target(&mut self, name: &ObjectName, owners: &[Origin]) {
        let Some(parts) = idents(name) else { return };
        let (qualifier, ident) = match parts.as_slice() {
            [ident] => (None, *ident),
            [qualifier, ident] => (Some(Name::new(qualifier)), *ident),
            [.., ident] => {
                let label = ident.value.clone();
                return self.push_column(ident, label, Vec::new(), Some(Doubt::Path));
            }
            [] => return,
        };
        let owners = owners.iter().filter(|origin| {
            let wanted = qualifier.as_ref();
            wanted.is_none_or(|qualifier| self.same(&origin.alias, qualifier))
        });
        let name = Name::new(ident);
        if self.hidden(&name) {
            return;
        }
        let (mut tables, mut doubt, mut any) = (Vec::new(), None, false);
        for owner in owners {
            any = true;
            match &owner.columns {
                Columns::Joined(_) => {}
                Columns::Table(table) => tables.push(*table),
                Columns::Created(columns) | Columns::Partial(columns) => {
                    if columns.iter().any(|column| self.same(column, &name)) {
                        return;
                    }
                    if matches!(owner.columns, Columns::Partial(_)) {
                        doubt = Some(Doubt::Derived);
                    }
                }
            }
        }
        if !any {
            // A field of a composite column.
            doubt = Some(Doubt::Path);
        }
        let label = match &qualifier {
            Some(qualifier) => format!("{}.{}", qualifier.text, name.text),
            None => name.text,
        };
        self.push_column(ident, label, tables, doubt);
    }

    fn assignments(&mut self, assignments: &[Assignment], owners: &[Origin]) {
        for assignment in assignments {
            match &assignment.target {
                AssignmentTarget::ColumnName(name) => self.target(name, owners),
                AssignmentTarget::Tuple(names) => {
                    for name in names {
                        self.target(name, owners);
                    }
                }
            }
        }
    }

    /// The `WITH` query that a table name means, and whether it can be used here.
    fn with_query(&self, name: &Name) -> Option<(Vec<Name>, bool)> {
        self.frames.iter().rev().find_map(|frame| {
            let Frame::Query {
                with,
                done,
                recursive,
                ..
            } = frame
            else {
                return None;
            };
            let mut queries = with.iter().enumerate().rev();
            let (index, (_, columns)) = queries.find(|(_, (own, _))| self.same(own, name))?;
            Some((columns.clone(), *recursive || index < *done))
        })
    }

    /// Reads the name of a table. `writes` leaves out the `WITH` queries.
    fn table(&mut self, name: &ObjectName, alias: Option<&TableAlias>, writes: bool) -> Origin {
        let Some(parts) = idents(name) else {
            return Origin {
                alias: alias.map_or_else(
                    || Name {
                        text: String::new(),
                        quoted: false,
                    },
                    |alias| Name::new(&alias.name),
                ),
                columns: Columns::Partial(Vec::new()),
            };
        };
        let ident = parts[parts.len() - 1];
        self.seen.insert(parts[0].span.start);
        let own = Name::new(ident);
        let shown = alias.map_or_else(|| own.clone(), |alias| Name::new(&alias.name));
        let renamed = alias.map(alias_columns).unwrap_or_default();
        let schema = match parts.as_slice() {
            [schema, _] => Some(Name::new(schema)),
            _ => None,
        };
        let mut doubt = self.changed.then_some(Doubt::Statement);
        if parts.len() > 2 {
            doubt = Some(Doubt::Path);
        }
        if parts.len() == 1 {
            let with = (!writes).then(|| self.with_query(&own)).flatten();
            if let Some((columns, usable)) = with {
                if usable {
                    let known = if renamed.is_empty() { columns } else { renamed };
                    return Origin {
                        alias: shown,
                        columns: Columns::Partial(known),
                    };
                }
                doubt = Some(Doubt::Derived);
            }
        }
        if parts.len() <= 2 && doubt != Some(Doubt::Derived) {
            if let Some(new) = self.new_table(schema.as_ref(), &own) {
                let columns = if self.changed || !renamed.is_empty() {
                    Columns::Partial(renamed)
                } else if new.complete {
                    Columns::Created(new.columns.clone())
                } else {
                    Columns::Partial(new.columns.clone())
                };
                return Origin {
                    alias: shown,
                    columns,
                };
            }
            // The search path can lead to it.
            if schema.is_none() && self.created.iter().any(|new| self.same(&new.name, &own)) {
                doubt = Some(Doubt::Statement);
            }
        }
        let index = self.tables.len();
        let table = TableRef {
            range: 0..0,
            schema,
            name: own,
            doubt,
        };
        self.tables.push((parts[0].span.start, table));
        Origin {
            alias: shown,
            columns: if renamed.is_empty() {
                Columns::Table(index)
            } else {
                Columns::Partial(renamed)
            },
        }
    }

    fn factor(&mut self, factor: &TableFactor, scope: &mut Scope) {
        let partial = |alias: &Option<TableAlias>, scope: &mut Scope| match alias {
            Some(alias) => scope.origins.push(Origin {
                alias: Name::new(&alias.name),
                columns: Columns::Partial(alias_columns(alias)),
            }),
            None => scope.doubt = Some(Doubt::Derived),
        };
        match factor {
            TableFactor::Table {
                name,
                alias,
                args: None,
                ..
            } => {
                let origin = self.table(name, alias.as_ref(), false);
                scope.origins.push(origin);
            }
            TableFactor::Table { name, alias, .. } | TableFactor::Function { name, alias, .. } => {
                let parts = idents(name).unwrap_or_default();
                if let Some(first) = parts.first() {
                    self.seen.insert(first.span.start);
                }
                match (alias, parts.last()) {
                    (None, Some(function)) => scope.origins.push(Origin {
                        alias: Name::new(function),
                        columns: Columns::Partial(Vec::new()),
                    }),
                    _ => partial(alias, scope),
                }
            }
            TableFactor::Derived {
                lateral,
                subquery,
                alias,
                ..
            } => {
                if !lateral {
                    self.hiding.push(ptr::from_ref(subquery.as_ref()));
                }
                partial(alias, scope);
            }
            TableFactor::NestedJoin {
                table_with_joins,
                alias,
            } => {
                self.joined(table_with_joins, scope);
                if alias.is_some() {
                    partial(alias, scope);
                }
            }
            _ => scope.doubt = Some(Doubt::Derived),
        }
    }

    fn joined(&mut self, tables: &TableWithJoins, scope: &mut Scope) {
        self.factor(&tables.relation, scope);
        for join in &tables.joins {
            self.factor(&join.relation, scope);
            if let Some(JoinConstraint::UsingAlias(names, alias)) = constraint(&join.join_operator)
            {
                let names = names.iter().filter_map(idents);
                let names = names.filter_map(|parts| parts.last().map(|name| Name::new(name)));
                scope.origins.push(Origin {
                    alias: Name::new(alias),
                    columns: Columns::Joined(names.collect()),
                });
            }
        }
    }

    /// Reads the columns in `USING`. The scope has to be in place.
    fn using(&mut self, tables: &[TableWithJoins]) {
        for join in tables.iter().flat_map(|tables| &tables.joins) {
            if let Some(JoinConstraint::Using(names) | JoinConstraint::UsingAlias(names, _)) =
                constraint(&join.join_operator)
            {
                for name in names {
                    self.listed(name);
                }
            }
        }
    }

    fn update(&mut self, update: &Update) {
        let mut scope = Scope::default();
        self.joined(&update.table, &mut scope);
        let owners = scope.origins.clone();
        let from = match &update.from {
            Some(UpdateTableFromKind::BeforeSet(from) | UpdateTableFromKind::AfterSet(from)) => {
                from.as_slice()
            }
            None => &[],
        };
        for tables in from {
            self.joined(tables, &mut scope);
        }
        self.frames.push(Frame::Scope(scope));
        self.using(std::slice::from_ref(&update.table));
        self.using(from);
        self.assignments(&update.assignments, &owners);
    }

    fn delete(&mut self, delete: &Delete) {
        let mut scope = Scope::default();
        let using = delete.using.as_deref().unwrap_or_default();
        for tables in using {
            self.joined(tables, &mut scope);
        }
        let (FromTable::WithFromKeyword(from) | FromTable::WithoutKeyword(from)) = &delete.from;
        for tables in from {
            // `DELETE FROM u USING users u` names the alias again.
            if let TableFactor::Table { name, .. } = &tables.relation
                && let Some([ident]) = idents(name).as_deref()
                && scope
                    .origins
                    .iter()
                    .any(|origin| self.same(&origin.alias, &Name::new(ident)))
            {
                self.seen.insert(ident.span.start);
                continue;
            }
            self.joined(tables, &mut scope);
        }
        self.frames.push(Frame::Scope(scope));
        self.using(using);
        self.using(from);
        for name in &delete.tables {
            self.wildcard(name);
            if let Some(first) = idents(name).as_deref().and_then(<[_]>::first) {
                self.seen.insert(first.span.start);
            }
        }
    }

    fn insert(&mut self, insert: &Insert) {
        let mut scope = Scope::default();
        let TableObject::TableName(name) = &insert.table else {
            scope.doubt = Some(Doubt::Statement);
            self.frames.push(Frame::Scope(scope));
            return;
        };
        let mut target = self.table(name, None, true);
        if let Some(alias) = &insert.table_alias {
            target.alias = Name::new(&alias.alias);
        }
        let owners = [target.clone()];
        let row = |name: Name, columns: Columns| Origin {
            alias: name,
            columns,
        };
        if let Some(source) = &insert.source {
            let source = source.as_ref();
            if matches!(source.body.as_ref(), SetExpr::Values(_)) {
                // MySQL can use the columns that were set before.
                self.doubtful.push(ptr::from_ref(source));
            } else if matches!(insert.on, Some(OnInsert::DuplicateKeyUpdate(_))) {
                // MySQL can use the tables of the query in the update.
                scope.doubt = Some(Doubt::Derived);
            }
            self.hiding.push(ptr::from_ref(source));
        }
        if let Some(aliases) = &insert.insert_alias
            && let Some([alias]) = idents(&aliases.row_alias).as_deref()
        {
            let columns = match &aliases.col_aliases {
                Some(names) => Columns::Partial(names.iter().map(Name::new).collect()),
                None => target.columns.clone(),
            };
            scope.origins.push(row(Name::new(alias), columns));
        }
        if let Some(OnInsert::OnConflict(_)) = &insert.on {
            let excluded = Name {
                text: "excluded".into(),
                quoted: false,
            };
            scope.origins.push(row(excluded, target.columns.clone()));
        }
        scope.origins.push(target);
        self.frames.push(Frame::Scope(scope));
        for column in &insert.columns {
            self.target(column, &owners);
        }
        self.assignments(&insert.assignments, &owners);
        match &insert.on {
            Some(OnInsert::DuplicateKeyUpdate(assignments)) => {
                self.assignments(assignments, &owners);
            }
            Some(OnInsert::OnConflict(conflict)) => {
                if let Some(ConflictTarget::Columns { columns, .. }) = &conflict.conflict_target {
                    for column in columns {
                        self.target(&ObjectName::from(vec![column.clone()]), &owners);
                    }
                }
                if let OnConflictAction::DoUpdate(update) = &conflict.action {
                    self.assignments(&update.assignments, &owners);
                }
            }
            _ => {}
        }
    }

    fn function(&mut self, function: &Function) {
        let FunctionArguments::List(list) = &function.args else {
            return;
        };
        let name = idents(&function.name).and_then(|parts| parts.last().copied());
        let word = name.and_then(|name| {
            let mut rules = self.rules.word_arguments.iter();
            rules.find(|(known, _)| name.value.eq_ignore_ascii_case(known))
        });
        for (index, argument) in list.args.iter().enumerate() {
            match argument {
                FunctionArg::ExprNamed {
                    name: Expr::Identifier(name),
                    ..
                } => {
                    self.ignored.insert(name.span.start);
                }
                FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Identifier(ident)))
                    if word.is_some_and(|(_, position)| *position == index) =>
                {
                    self.ignored.insert(ident.span.start);
                }
                FunctionArg::Unnamed(FunctionArgExpr::QualifiedWildcard(name)) => {
                    self.wildcard(name);
                }
                _ => {}
            }
        }
    }

    /// `(address).city` and `tags[1]`. Only the first part is a column.
    fn field(&mut self, root: &Expr, chain: &[AccessExpr]) {
        for (index, access) in chain.iter().enumerate() {
            let AccessExpr::Dot(Expr::Identifier(part)) = access else {
                continue;
            };
            self.ignored.insert(part.span.start);
            if index == 0
                && let Expr::Identifier(owner) = root
                && self.origin(&Name::new(owner)).is_some()
            {
                self.ignored.insert(owner.span.start);
                self.qualified(owner, part);
            } else {
                let label = part.value.clone();
                self.push_column(part, label, Vec::new(), Some(Doubt::Path));
            }
        }
    }
}

impl Visitor for Resolver<'_> {
    type Break = ();

    fn pre_visit_statement(&mut self, statement: &Statement) -> ControlFlow<()> {
        match statement {
            Statement::Insert(insert) => self.insert(insert),
            Statement::Update(update) => self.update(update),
            Statement::Delete(delete) => self.delete(delete),
            Statement::Query(_) => self.frames.push(Frame::Scope(Scope::default())),
            _ => self.frames.push(Frame::Scope(Scope {
                doubt: Some(Doubt::Statement),
                ..Scope::default()
            })),
        }
        ControlFlow::Continue(())
    }

    fn post_visit_statement(&mut self, _: &Statement) -> ControlFlow<()> {
        self.frames.pop();
        ControlFlow::Continue(())
    }

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
        let address = ptr::from_ref(query);
        let with = query.with.as_ref();
        self.frames.push(Frame::Query {
            with: with
                .iter()
                .flat_map(|with| &with.cte_tables)
                .map(|own| (Name::new(&own.alias.name), alias_columns(&own.alias)))
                .collect(),
            done: 0,
            recursive: with.is_some_and(|with| with.recursive),
            hides: self.hiding.contains(&address),
            doubt: self.doubtful.contains(&address).then_some(Doubt::Statement),
            tail: Vec::new(),
        });
        for lock in &query.locks {
            if let Some(first) = lock
                .of
                .as_ref()
                .and_then(idents)
                .as_deref()
                .and_then(<[_]>::first)
            {
                self.seen.insert(first.span.start);
            }
        }
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
        let ended = self.frames.pop();
        if let Some(Frame::Query {
            with, done, tail, ..
        }) = self.frames.last_mut()
        {
            if *done < with.len() {
                *done += 1;
            } else if let Some(Frame::Query { tail: inner, .. }) = ended {
                // `(SELECT …) ORDER BY …`
                tail.extend(inner);
            }
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_select(&mut self, select: &Select) -> ControlFlow<()> {
        let mut scope = Scope::default();
        for tables in &select.from {
            self.joined(tables, &mut scope);
        }
        if !select.lateral_views.is_empty() || !select.connect_by.is_empty() {
            scope.doubt = Some(Doubt::Derived);
        }
        for target in select.into.iter().flat_map(|into| &into.targets) {
            // A new table, or a variable.
            let parts = match target {
                Expr::Identifier(ident) => vec![ident],
                Expr::CompoundIdentifier(parts) => parts.iter().collect(),
                _ => continue,
            };
            if let Some(first) = parts.first() {
                self.ignored.insert(first.span.start);
            }
            self.add(&parts, Vec::new(), false);
        }
        let mut places = Places::default();
        let _ = select.distinct.visit(&mut places);
        let _ = select.group_by.visit(&mut places);
        let _ = select.having.visit(&mut places);
        let _ = select.qualify.visit(&mut places);
        scope.alias_places = places.0;
        for item in &select.projection {
            match item {
                SelectItem::ExprWithAlias { alias, .. } => scope.aliases.push(Name::new(alias)),
                SelectItem::ExprWithAliases { aliases, .. } => {
                    scope.aliases.extend(aliases.iter().map(Name::new));
                }
                SelectItem::UnnamedExpr(Expr::Function(function)) if self.rules.implicit_names => {
                    let parts = idents(&function.name).unwrap_or_default();
                    scope
                        .aliases
                        .extend(parts.last().map(|name| Name::new(name)));
                }
                SelectItem::UnnamedExpr(expr) => {
                    scope.unnamed |=
                        !matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_));
                }
                _ => {}
            }
        }
        self.frames.push(Frame::Scope(scope));
        self.using(&select.from);
        for item in &select.projection {
            if let SelectItem::QualifiedWildcard(
                SelectItemQualifiedWildcardKind::ObjectName(name),
                _,
            ) = item
            {
                self.wildcard(name);
            }
        }
        ControlFlow::Continue(())
    }

    fn post_visit_select(&mut self, _: &Select) -> ControlFlow<()> {
        if let Some(Frame::Scope(scope)) = self.frames.pop()
            && let Some(Frame::Query { tail, .. }) = self.frames.last_mut()
        {
            tail.push(scope);
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_order_by(&mut self, _: &OrderBy) -> ControlFlow<()> {
        let mut merged = Scope {
            aliases_everywhere: true,
            ..Scope::default()
        };
        if let Some(Frame::Query { tail, .. }) = self.frames.last() {
            for scope in tail {
                merged.origins.extend(scope.origins.iter().cloned());
                merged.aliases.extend(scope.aliases.iter().cloned());
                merged.unnamed |= scope.unnamed;
                merged.doubt = merged.doubt.or(scope.doubt);
            }
            if tail.is_empty() {
                merged.doubt = Some(Doubt::Derived);
            }
        }
        self.frames.push(Frame::Scope(merged));
        ControlFlow::Continue(())
    }

    fn post_visit_order_by(&mut self, _: &OrderBy) -> ControlFlow<()> {
        self.frames.pop();
        ControlFlow::Continue(())
    }

    /// Relations that no scope has read, so that none is passed over in silence.
    fn pre_visit_relation(&mut self, relation: &ObjectName) -> ControlFlow<()> {
        if let Some(parts) = idents(relation)
            && !self.seen.contains(&parts[0].span.start)
        {
            self.table(relation, None, false);
            if let Some((_, table)) = self.tables.last_mut() {
                table.doubt = table.doubt.or(Some(Doubt::Statement));
            }
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
        match expr {
            Expr::Identifier(ident)
                if !self.ignored.contains(&ident.span.start)
                    && !ident.value.starts_with('@')
                    && (ident.quote_style.is_some()
                        || !ident.value.eq_ignore_ascii_case("default")) =>
            {
                self.column(ident);
            }
            Expr::CompoundIdentifier(parts) => match parts.as_slice() {
                [first, ..]
                    if first.value.starts_with('@') || self.ignored.contains(&first.span.start) => {
                }
                [qualifier, ident] => self.qualified(qualifier, ident),
                [.., ident] => {
                    let label = parts.iter().map(|part| part.value.as_str());
                    let label = label.collect::<Vec<_>>().join(".");
                    self.push_column(ident, label, Vec::new(), Some(Doubt::Path));
                }
                [] => {}
            },
            Expr::CompoundFieldAccess { root, access_chain } => self.field(root, access_chain),
            Expr::Function(function) => self.function(function),
            Expr::MatchAgainst { columns, .. } => {
                for column in columns {
                    self.listed(column);
                }
            }
            _ => {}
        }
        ControlFlow::Continue(())
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;
    use crate::db::sql_tools::parse::MAX_OPERATORS;

    fn read(sql: &str, kind: &Db) -> Result<Names, Doubt> {
        let rules = kind.engine().editor().names.ok_or(Doubt::Statement)?;
        resolve(sql, kind, rules, "public")
    }

    /// Every column with the tables that it can belong to. `?` marks a doubt.
    fn columns(sql: &str, kind: &Db) -> String {
        let names = match read(sql, kind) {
            Ok(names) => names,
            Err(doubt) => return format!("{doubt:?}"),
        };
        let mut lines = names
            .columns
            .iter()
            .map(|column| {
                let tables = column.tables.iter();
                let tables = tables.map(|table| names.tables[*table].name.text.as_str());
                let tables = tables.collect::<Vec<_>>().join("+");
                let doubt = if column.doubt.is_some() { "?" } else { "" };
                let end = column.label.rsplit('.').next().unwrap_or_default();
                if end != "*" {
                    let text = &sql[column.range.clone()];
                    assert_eq!(text.trim_matches(['"', '`']), end, "{sql}");
                }
                format!("{}={tables}{doubt}", column.label)
            })
            .collect::<Vec<_>>();
        lines.sort();
        lines.join(" ")
    }

    fn tables(sql: &str, kind: &Db) -> String {
        let names = match read(sql, kind) {
            Ok(names) => names,
            Err(doubt) => return format!("{doubt:?}"),
        };
        let shown = names.tables.iter().map(|table| {
            let schema = table.schema.as_ref();
            let schema = schema.map(|s| format!("{}.", s.text)).unwrap_or_default();
            let doubt = if table.doubt.is_some() { "?" } else { "" };
            format!("{schema}{}{doubt}", table.name.text)
        });
        shown.collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn test_should_find_what_each_column_can_belong_to() {
        let cases = [
            ("select u.name from users u", "u.name=users"),
            ("select name from users, log", "name=users+log"),
            ("select x.name from users u", "x.name="),
            ("select x.* from users u", "x.*="),
            ("select nmae", "nmae="),
            (
                "select a from t union select b from s order by c",
                "a=t b=s c=t+s",
            ),
            (
                "select a from t where exists (select 1 from s where s.b = t.c and d = 1)",
                "a=t d=s+t s.b=s t.c=t",
            ),
            ("select 1 from t join s using (id)", "id=t+s"),
            // A subquery in FROM does not see its neighbors.
            ("select a from t, (select b from s) x", "a=t? b=s"),
            (
                "select a from t, lateral (select b from s) x",
                "a=t? b=s+t?",
            ),
            ("select x.b from (select 1 as b) x", "x.b=?"),
            ("select x.b from (select 1) x(b)", ""),
            // Names of the result.
            (
                "select a as total from t group by total having total > 1 order by total",
                "a=t",
            ),
            ("select a as total from t where total > 1", "a=t total=t?"),
            // WITH queries.
            ("with q as (select a from t) select q.b from q", "a=t q.b=?"),
            ("with q(b) as (select a from t) select q.b from q", "a=t"),
            ("with t as (select a from t) select 1 from t", "a=t"),
            // Functions, paths, variables and words.
            ("select g.x from generate_series(1, 2) g", "g.x=?"),
            ("select a.b.c from t", "a.b.c=?"),
            ("select (addr).city from t", "addr=t city=?"),
            ("select t.tags[1], tags[2] from t", "t.tags=t tags=t"),
            ("select a from t where b = $1 and c = :d", "a=t b=t c=t"),
            ("select ctid, t.xmin, current_role, to_json(t) from t", ""),
            ("select count(t.*), count(*) from t", ""),
            // Writing.
            (
                "update t set a = b, c = s.d from s where e = 1 returning f",
                "a=t b=t+s c=t e=t+s f=t+s s.d=s",
            ),
            ("delete from t using s where t.a = s.b", "s.b=s t.a=t"),
            (
                "insert into t (a, b) select c, d from s returning e",
                "a=t b=t c=s d=s e=t",
            ),
            (
                "insert into t (a) values (default) on conflict (b) do update set c = excluded.d \
                 + t.e",
                "a=t b=t c=t excluded.d=t t.e=t",
            ),
            (
                "with q as (insert into t (a) values (1) returning b) select 1 from q",
                "a=t b=t",
            ),
            // Tables of the same SQL.
            (
                "create table n (a int); insert into n (a, b) values (1, 2)",
                "b=",
            ),
            (
                "select a from t; alter table t add b int; select b from t",
                "a=t b=t?",
            ),
            // The schema can be left out or not.
            (
                "create table public.n (a int); insert into n (a, b) select a, c from public.n",
                "b= c=",
            ),
            (
                "create table x.t (a int); insert into x.t select a from t where b > 1",
                "a=t b=t",
            ),
            (
                "create table if not exists t (a int); select a, b from t",
                "b=?",
            ),
            (
                "create table n (a int); update n set a = 1 where ctid = n.ctid",
                "",
            ),
            (
                "select a into public.n from t; select b from public.n",
                "a=t b=?",
            ),
            // Names that the engine chooses.
            (
                "select a, count(*) from t group by a order by count, b",
                "a=t a=t b=t",
            ),
            ("select sum(b)::int from t order by sum", "b=t sum=t?"),
            ("select sum(b)::int from t where sum > 1", "b=t sum=t"),
            (
                "select j.id, j.a from t join s using (id) as j",
                "id=t+s j.a=",
            ),
            ("select from where", "Syntax"),
        ];
        for (sql, expected) in cases {
            assert_eq!(columns(sql, &Db::Postgres), expected, "{sql}");
        }
    }

    #[test]
    fn test_should_find_every_table() {
        let cases = [
            ("select * from a join b on true, c", "a b c"),
            ("select * from (a join b on true)", "a b"),
            ("select * from sales.a", "sales.a"),
            ("select * from x.sales.a", "a?"),
            ("with q as (select * from a) select * from q, b", "a b"),
            ("with a as (select * from a) select * from a", "a?"),
            (
                "with recursive q as (select 1 union all select * from q) select * from q",
                "",
            ),
            ("select * from f(1), a", "a"),
            ("select * from a for update of a", "a"),
            ("table a", "Syntax"),
            ("explain select * from a", "a"),
            ("create table n as select * from a; select * from n", "a"),
            ("drop table a; select * from a", "a?"),
            ("begin; delete from a; commit", "a"),
            ("create table x.a (b int); select * from x.a, a", "a?"),
            ("create temp table a (b int); select * from pg_temp.a", ""),
        ];
        for (sql, expected) in cases {
            assert_eq!(tables(sql, &Db::Postgres), expected, "{sql}");
        }
    }

    #[test]
    fn test_should_read_the_grammar_of_each_engine() {
        let cases = [
            (
                Db::Mysql,
                "select timestampdiff(day, a, b), \"text\", @x, @@global.y from t",
                "a=t b=t",
            ),
            (
                Db::Mysql,
                "update t join s on t.id = s.id set t.a = s.b, c = 1",
                "c=t+s s.b=s s.id=s t.a=t t.id=t",
            ),
            (
                Db::Mysql,
                "delete u from users u where u.a = 1",
                "u.a=users",
            ),
            (
                Db::Mysql,
                "insert into t (a) values (1) on duplicate key update b = values(b)",
                "a=t b=t b=t",
            ),
            (Db::MariaDb, "insert into t set a = 1", "a=t"),
            (
                Db::Mysql,
                "select a from t where match(b) against ('x')",
                "a=t b=t",
            ),
            (Db::Mysql, "select /*! a */ b from t", "Syntax"),
            (Db::Mysql, "select `a b` from t", "a b=t"),
            (
                Db::Mysql,
                "select a from t where b = current_user",
                "a=t b=t",
            ),
            (
                Db::Mysql,
                "select count(*) from t order by `count(*)`, count",
                "count(*)=t? count=t",
            ),
            (
                Db::Sqlite,
                "create table n (a int); insert into n (rowid) select max(n.rowid) from n",
                "",
            ),
            (
                Db::Sqlite,
                "select rowid, \"text\", a from t",
                "a=t text=t?",
            ),
            (Db::Sqlite, "select a from t where t match 'x'", "a=t t=t?"),
        ];
        for (kind, sql, expected) in cases {
            assert_eq!(columns(sql, &kind), expected, "{sql}");
        }
        assert_eq!(tables("delete from u using users u", &Db::Mysql), "users");
        assert_eq!(tables("select 1 from dual", &Db::Mysql), "dual");
    }

    #[test]
    fn test_should_compare_the_case_like_the_engine() {
        let name = |text: &str, quoted| Name {
            text: text.into(),
            quoted,
        };
        assert!(name("Users", false).means("users", &Db::Postgres));
        assert!(!name("Users", false).means("Users", &Db::Postgres));
        assert!(name("Users", true).means("Users", &Db::Postgres));
        assert!(!name("Users", true).means("users", &Db::Postgres));
        assert!(name("Users", true).means("users", &Db::Sqlite));
        assert!(name("ÄPFEL", false).means("Äpfel", &Db::Postgres));
    }

    #[test]
    fn test_should_survive_deep_and_long_sql() {
        let run = || {
            let half = MAX_BYTES / 2 - 100;
            let deep = format!("select {}1{}", "(".repeat(5_000), ")".repeat(5_000));
            let sum = format!("select {} from t", "1+".repeat(half) + "a");
            let union = "select a from t union ".repeat(MAX_BYTES / 24) + "select a from t";
            let and = format!("select 1 from t where a{}", " and a".repeat(MAX_BYTES / 7));
            assert_eq!(columns(&deep, &Db::Postgres), "TooLong");
            assert_eq!(
                columns(&"x".repeat(MAX_BYTES + 1), &Db::Postgres),
                "TooLong"
            );
            for sql in [sum, union, and] {
                assert_eq!(columns(&sql, &Db::Postgres), "TooLong");
            }
            let count = MAX_OPERATORS;
            let sum = format!("select {}a from t", "a+".repeat(count));
            let union = "select a from t union ".repeat(count) + "select a from t";
            let and = format!("select 1 from t where a{}", " and a".repeat(count));
            let not = format!("select {}a from t", "not ".repeat(50));
            for sql in [sum, union, and, not] {
                assert!(read(&sql, &Db::Postgres).is_ok_and(|names| !names.columns.is_empty()));
            }
        };
        let thread = thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(run);
        assert!(thread.is_ok_and(|thread| thread.join().is_ok()));
    }
}
