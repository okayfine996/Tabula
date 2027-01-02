//! Links refer to a source range in a single draft. No database name, SQL or
//! connection information is passed through the LSP URI.
use std::{
    collections::BTreeSet,
    ops::Range,
    rc::{Rc, Weak},
};

use anyhow::Result;
use gpui_kit::{
    App, EntityInputHandler as _, Task, WeakEntity, Window,
    component::input::{DefinitionProvider, EditorState, HoverProvider, Rope, RopeExt as _},
};
use lsp_types::{Hover, HoverContents, LocationLink, MarkupContent, MarkupKind};

use super::{SqlCompletionProvider, editor_range};
use crate::{
    config::connection::DatabaseKind,
    db::{
        QueryResultSet,
        schema::TableSchema,
        sql_tools::{
            document::Document,
            insight,
            names::{Name, Projection, TableRef},
        },
    },
    i18n::{schema_counts, tf, tr},
};

/// Retain only the projection, not the SQL or a connection. A result
/// cannot inherit a new primary key just because the editor has changed.
#[derive(Clone, Debug)]
pub(crate) struct Source {
    projection: Projection,
    namespace: String,
    provider: Weak<SqlCompletionProvider>,
}

impl Source {
    pub(crate) fn read(
        sql: &str,
        provider: &Rc<SqlCompletionProvider>,
        namespace: &str,
    ) -> Option<Self> {
        Some(Self {
            projection: Projection::read(sql, &provider.kind.borrow())?,
            namespace: namespace.to_owned(),
            provider: Rc::downgrade(provider),
        })
    }

    /// An identical column name in two unrelated tables does not establish
    /// row identity. Leave that alignment to the manual key selector.
    pub(crate) fn common_key(
        &self,
        before: &QueryResultSet,
        other: &Self,
        after: &QueryResultSet,
    ) -> Option<BTreeSet<String>> {
        if !self.provider.ptr_eq(&other.provider) || self.namespace != other.namespace {
            return None;
        }
        let (table, keys) = self.primary_key(before)?;
        let (other_table, other_keys) = other.primary_key(after)?;
        (table == other_table && keys == other_keys).then_some(keys)
    }

    pub(crate) fn primary_key(&self, set: &QueryResultSet) -> Option<(String, BTreeSet<String>)> {
        let provider = self.provider.upgrade()?;
        let table = provider.listed(
            &self.projection.table,
            self.projection.schema.as_ref(),
            &self.namespace,
        )?;
        let cache = provider.schemas.borrow();
        let schema = cache.get(&table)?;
        let mut keys = BTreeSet::new();
        for field in schema.columns.iter().filter(|c| c.primary_key) {
            if !self
                .projection
                .includes(&field.name, &provider.kind.borrow())
                || set.columns.iter().filter(|c| c.name == field.name).count() != 1
            {
                return None;
            }
            keys.insert(field.name.clone());
        }
        (!keys.is_empty()).then_some((table, keys))
    }
}

impl SqlCompletionProvider {
    fn listed(&self, name: &Name, schema: Option<&Name>, namespace: &str) -> Option<String> {
        let dialect = self.kind.borrow();
        let rules = dialect.engine().editor().names?;
        if schema.is_some_and(|s| !s.means(namespace, &dialect)) {
            return None;
        }
        let tables = self.tables.lock();
        let mut found = tables.iter().filter(|candidate| {
            (!rules.table_case || name.text == **candidate) && name.means(candidate, &dialect)
        });
        let table = found.next()?;
        found.next().is_none().then(|| table.clone())
    }
}

#[derive(Debug)]
pub(crate) struct Target {
    pub(crate) origin: Range<usize>,
    /// Byte offset of the actual relation, including the correct side of a self-join.
    pub(crate) relation: usize,
    pub(crate) table: String,
    pub(crate) field: Option<String>,
    pub(crate) schema: Option<Rc<TableSchema>>,
}

impl Target {
    pub(crate) fn summary(&self) -> String {
        let Some(schema) = &self.schema else {
            return self.table.clone();
        };
        if let Some(field) = self.field.as_ref()
            && let Some(column) = schema.columns.iter().find(|c| c.name == *field)
        {
            let mut details = vec![format!("{}.{field}", self.table), column.data_type.clone()];
            if column.primary_key {
                details.push(tr("主键").into());
            }
            details.push(
                if column.nullable && !column.primary_key {
                    tr("可空")
                } else {
                    tr("非空")
                }
                .into(),
            );
            if let Some(comment) = column.comment.as_ref().filter(|c| !c.is_empty()) {
                details.push(comment.chars().take(140).collect());
            }
            for fk in schema
                .foreign_keys
                .iter()
                .filter(|key| key.column == *field)
                .take(3)
            {
                details.push(format!(
                    "→ {}.{}",
                    fk.referenced_table, fk.referenced_column
                ));
            }
            return details.join(" · ");
        }
        let mut fields = schema
            .columns
            .iter()
            .take(5)
            .map(|c| format!("{} {}", c.name, c.data_type))
            .collect::<Vec<_>>();
        if schema.columns.len() > fields.len() {
            fields.push("…".to_owned());
        }
        let counts = schema_counts(
            schema.columns.len(),
            schema.indexes.len(),
            schema.foreign_keys.len(),
        );
        let mut summary = format!("{} · {counts}", self.table);
        if !fields.is_empty() {
            summary.push_str(" · ");
            summary.push_str(&fields.join(", "));
        }
        summary
    }
}

/// Shared by the editor and inspector. A session change invalidates the
/// catalog link without keeping the disconnected session alive.
#[derive(Debug)]
pub(crate) struct Navigation {
    pub(crate) document: Document,
    dialect: DatabaseKind,
    // An offline draft can resolve local aliases. Only a live catalog can
    // resolve a table or column, even if a previous connection used this name.
    provider: Option<Weak<SqlCompletionProvider>>,
    namespace: String,
}

impl Navigation {
    pub(crate) const CATALOG: &'static str = "tabula://catalog/definition";
    pub(crate) const LOCAL: &'static str = "tabula://editor/current";

    pub(crate) fn new(
        document: Document,
        dialect: DatabaseKind,
        provider: Option<&Rc<SqlCompletionProvider>>,
        namespace: String,
    ) -> Self {
        Self {
            document,
            dialect,
            provider: provider.map(Rc::downgrade),
            namespace,
        }
    }

    pub(crate) fn belongs_to(
        &self,
        dialect: &DatabaseKind,
        provider: Option<&Rc<SqlCompletionProvider>>,
        namespace: &str,
    ) -> bool {
        &self.dialect == dialect
            && self.namespace == namespace
            && match (&self.provider, provider) {
                (None, None) => true,
                (Some(saved), Some(live)) => saved.ptr_eq(&Rc::downgrade(live)),
                _ => false,
            }
    }

    fn table(&self, reference: &TableRef, provider: &SqlCompletionProvider) -> Option<String> {
        if reference.doubt.is_some() {
            return None;
        }
        provider.listed(&reference.name, reference.schema.as_ref(), &self.namespace)
    }

    pub(crate) fn target(&self, offset: usize) -> Option<Target> {
        let provider = self.provider.as_ref()?.upgrade()?;
        let names = &self.document.names;
        let contains = |r: &Range<usize>| r.start <= offset && offset <= r.end;
        let cache = provider.schemas.borrow();
        if let Some(reference) = names.tables.iter().find(|t| contains(&t.range)) {
            let table = self.table(reference, &provider)?;
            return Some(Target {
                origin: reference.range.clone(),
                relation: reference.range.start,
                schema: cache.get(&table).cloned(),
                table,
                field: None,
            });
        }
        let column = names
            .columns
            .iter()
            .find(|c| c.doubt.is_none() && contains(&c.range))?;
        // Every possible source must be known. An uncached join partner
        // could contain the same column and make the resolution ambiguous.
        let mut result = None;
        for &i in &column.tables {
            let reference = names.tables.get(i)?;
            let table = self.table(reference, &provider)?;
            let schema = cache.get(&table)?;
            let kind = provider.kind.borrow();
            for field in schema
                .columns
                .iter()
                .filter(|c| column.name.means(&c.name, &kind))
            {
                if result.is_some() {
                    return None;
                }
                result = Some(Target {
                    origin: column.range.clone(),
                    relation: reference.range.start,
                    table: table.clone(),
                    field: Some(field.name.clone()),
                    schema: Some(schema.clone()),
                });
            }
        }
        result
    }

    pub(crate) fn uncached(&self) -> Vec<String> {
        let Some(provider) = self.provider.as_ref().and_then(Weak::upgrade) else {
            return Vec::new();
        };
        let mut tables = Vec::new();
        let cache = provider.schemas.borrow();
        for reference in self.document.names.tables.iter().take(128) {
            if let Some(table) = self.table(reference, &provider)
                && !cache.contains_key(&table)
                && !tables.contains(&table)
            {
                tables.push(table);
                if tables.len() == 10 {
                    break;
                }
            }
        }
        // Retain completion for incomplete statements and dialects without
        // a name resolver. This fallback never creates navigation links.
        if self.document.names.tables.is_empty() {
            return provider.uncached(&self.document.sql);
        }
        tables
    }

    fn link(&self, rope: &Rope, offset: usize) -> Option<LocationLink> {
        let sql = &self.document.sql;
        let (origin, target, uri) = if let Some(target) = self.target(offset) {
            (target.origin.clone(), target.origin, Self::CATALOG)
        } else {
            let info = insight::symbol(sql, offset, &self.dialect)?;
            if info.origin == info.definition {
                return None;
            }
            (info.origin, info.definition, Self::LOCAL)
        };
        let range = editor_range(rope, target);
        Some(LocationLink {
            origin_selection_range: Some(editor_range(rope, origin)),
            target_uri: uri.parse().ok()?,
            target_range: range,
            target_selection_range: range,
        })
    }

    pub(crate) fn hover_provider(
        self: &Rc<Self>,
        editor: WeakEntity<EditorState>,
    ) -> Rc<dyn HoverProvider> {
        Rc::new(EditorHover {
            editor,
            analysis: self.clone(),
        })
    }

    fn describe(&self, rope: &Rope, offset: usize) -> Option<Hover> {
        let (origin, value) = if let Some(target) = self.target(offset) {
            (target.origin.clone(), target.summary())
        } else {
            let info = insight::symbol(&self.document.sql, offset, &self.dialect)?;
            // A local reference can still be described even when we cannot
            // resolve a unique catalog object (e.g. a CTE or foreign schema).
            let title = match &info.column {
                Some(field) => format!("{}.{field}", info.table),
                None => info.alias.as_ref().map_or_else(
                    || info.table.clone(),
                    |alias| tf!("{} · 别名 {alias}", "{} · alias {alias}", info.table),
                ),
            };
            let value = tf!(
                "{title} · 出现 {} 次",
                "{title} · {} occurrences",
                info.occurrences.len()
            );
            (info.origin, value)
        };
        if !origin.contains(&offset) {
            return None;
        }
        Some(Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::PlainText,
                value,
            }),
            range: Some(editor_range(rope, origin)),
        })
    }
}

/// The editor maps empty space to the nearest caret. Use the glyph under
/// the pointer for tooltips, keeping the caret semantics for F12.
struct EditorHover {
    editor: WeakEntity<EditorState>,
    analysis: Rc<Navigation>,
}

impl HoverProvider for EditorHover {
    fn hover(
        &self,
        _: &Rope,
        _: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Option<Hover>>> {
        let editor = self.editor.clone();
        let analysis = self.analysis.clone();
        // The editor is still borrowed while it calls the provider.
        window.spawn(cx, async move |cx| {
            cx.update(|window, cx| {
                editor.upgrade()?.update(cx, |editor, cx| {
                    if editor.text() != analysis.document.sql.as_str() {
                        return None;
                    }
                    let point = window.mouse_position();
                    let index = editor.character_index_for_point(point, window, cx)?;
                    let text = editor.text();
                    analysis.describe(text, text.offset_utf16_to_offset(index))
                })
            })
        })
    }
}

impl DefinitionProvider for Navigation {
    fn definitions(
        &self,
        rope: &Rope,
        offset: usize,
        _: &mut Window,
        _: &mut App,
    ) -> Task<Result<Vec<LocationLink>>> {
        let link = (rope == self.document.sql.as_str())
            .then(|| self.link(rope, offset))
            .flatten();
        Task::ready(Ok(link.into_iter().collect()))
    }
}
