//! What a statement that writes can rely on.

/// The transactions of an engine. Whether changes of the structure take part in one is in
/// [`GuardRules::ddl_commits`](super::GuardRules::ddl_commits).
#[derive(Debug)]
pub struct WriteRules {
    /// Statements that only run outside of a transaction: the first word, and words that occur
    /// anywhere after it.
    pub alone: &'static [&'static [&'static str]],
    /// Tables can lack transactions, so each one has to be asked.
    pub mixed_tables: bool,
}

impl WriteRules {
    /// Whether a statement with these words has to run outside of a transaction.
    pub fn runs_alone(&self, words: &[String]) -> bool {
        self.alone.iter().any(|rule| {
            let mut rule = rule.iter();
            rule.next().map(ToString::to_string).as_ref() == words.first()
                && rule.all(|word| words.iter().skip(1).any(|found| found == word))
        })
    }
}
