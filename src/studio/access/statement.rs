//! The parts of a `GRANT` statement, for servers that list their grants as statements.

/// What a `GRANT` statement gives. The server's own text stays the reference; this only shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement {
    /// The object as written, without identifier quotes. A granted role has none.
    pub object: Option<String>,
    pub rights: Vec<String>,
    pub grantable: bool,
}

impl Statement {
    /// Returns `None` for any other statement, such as a `REVOKE`.
    pub fn parse(text: &str) -> Option<Self> {
        const GRANT: &str = "GRANT ";
        const ON: &str = " ON ";
        const TO: &str = " TO ";
        let body = text.trim().strip_prefix(GRANT)?;
        let to = find(body, TO)?;
        let (given, account) = (body.get(..to)?, body.get(to + TO.len()..)?);
        let (rights, object) = match find(given, ON) {
            Some(on) => (
                given.get(..on)?,
                Some(plain(given.get(on + ON.len()..)?.trim())),
            ),
            None => (given, None),
        };
        let mut names = Vec::new();
        let mut rest = rights;
        while let Some(comma) = find(rest, ",") {
            names.push(plain(rest.get(..comma)?.trim()));
            rest = rest.get(comma + 1..)?;
        }
        names.push(plain(rest.trim()));
        Some(Self {
            object,
            rights: names,
            grantable: find(account, " WITH GRANT OPTION").is_some()
                || find(account, " WITH ADMIN OPTION").is_some(),
        })
    }
}

/// Finds `needle` outside of quotes and parentheses.
fn find(text: &str, needle: &str) -> Option<usize> {
    let mut quote = None;
    let mut depth = 0_usize;
    for (at, ch) in text.char_indices() {
        match (quote, ch) {
            (Some(open), _) if ch == open => quote = None,
            (Some(_), _) => {}
            (None, _) if depth == 0 && text.get(at..)?.starts_with(needle) => return Some(at),
            (None, '`' | '\'' | '"') => quote = Some(ch),
            (None, '(') => depth += 1,
            (None, ')') => depth = depth.saturating_sub(1),
            (None, _) => {}
        }
    }
    None
}

fn plain(name: &str) -> String {
    name.replace('`', "")
}

#[cfg(test)]
mod tests {
    use super::Statement;

    fn parts(text: &str) -> (Option<String>, String, bool) {
        let grant = Statement::parse(text).unwrap();
        (grant.object, grant.rights.join("|"), grant.grantable)
    }

    #[test]
    fn test_should_read_the_parts_of_a_grant() {
        assert_eq!(
            parts("GRANT SELECT (`id`, `name`), INSERT ON `shop`.`city` TO `reader`@`%`"),
            (
                Some("shop.city".into()),
                "SELECT (id, name)|INSERT".into(),
                false
            )
        );
        assert_eq!(
            parts("GRANT BACKUP_ADMIN,CLONE_ADMIN ON *.* TO `root`@`%` WITH GRANT OPTION"),
            (Some("*.*".into()), "BACKUP_ADMIN|CLONE_ADMIN".into(), true)
        );
        assert_eq!(
            parts("GRANT `boss`@`%` TO `reader`@`%`"),
            (None, "boss@%".into(), false)
        );
    }

    #[test]
    fn test_should_not_split_inside_a_quoted_name() {
        assert_eq!(
            parts("GRANT SELECT ON `a TO b ON c`.* TO `x WITH GRANT OPTION`@`%`"),
            (Some("a TO b ON c.*".into()), "SELECT".into(), false)
        );
    }

    #[test]
    fn test_should_leave_other_statements_alone() {
        assert_eq!(
            Statement::parse("REVOKE SELECT ON `shop`.* FROM `reader`@`%`"),
            None
        );
    }
}
