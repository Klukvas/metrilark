//! Held / deleted property keys are hidden in query filters (card 3-04).

use std::collections::BTreeSet;

/// Keys that must not appear in filters or dimension values for reports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HiddenPropertyKeys {
    keys: BTreeSet<String>,
}

impl HiddenPropertyKeys {
    pub fn contains(&self, key: &str) -> bool {
        self.keys.contains(key)
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &str> + '_ {
        self.keys.iter().map(String::as_str)
    }

    /// Drop filter clauses that name a hidden key; returns whether any were removed.
    pub fn filter_prop_keys<'a, I>(&self, requested: I) -> (Vec<&'a str>, bool)
    where
        I: IntoIterator<Item = &'a str>,
    {
        let mut kept = Vec::new();
        let mut removed = false;
        for key in requested {
            if self.contains(key) {
                removed = true;
            } else {
                kept.push(key);
            }
        }
        (kept, removed)
    }
}

impl<S: Into<String>> FromIterator<S> for HiddenPropertyKeys {
    fn from_iter<I: IntoIterator<Item = S>>(iter: I) -> Self {
        Self {
            keys: iter.into_iter().map(Into::into).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_key_filtered_like_deleted() {
        let hidden: HiddenPropertyKeys = ["email", "held_key"].into_iter().collect();
        assert!(hidden.contains("held_key"));
        let (kept, removed) = hidden.filter_prop_keys(["utm_source", "held_key", "path"]);
        assert!(removed);
        assert_eq!(kept, vec!["utm_source", "path"]);
    }
}
