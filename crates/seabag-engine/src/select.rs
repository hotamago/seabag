//! Which entries of an archive a job is about, and where they go below the destination.

use std::collections::HashSet;

use crate::proto::Selection;

/// Maps the path of an entry to its path in the destination.
pub struct Selector {
    /// `None` takes everything.
    paths: Option<HashSet<String>>,
    base: String,
}

impl Selector {
    pub fn new(selection: Option<&Selection>) -> Selector {
        let trim = |path: &str| path.trim_matches('/').to_owned();
        Selector {
            paths: selection.map(|selection| selection.paths.iter().map(|path| trim(path)).collect()),
            base: selection.map(|selection| trim(&selection.base)).unwrap_or_default(),
        }
    }

    /// The path below the destination, or `None` when the entry was not selected.
    pub fn map<'p>(&self, path: &'p str) -> Option<&'p str> {
        if let Some(paths) = &self.paths
            && !contains(paths, path)
        {
            return None;
        }
        if self.base.is_empty() {
            return Some(path);
        }
        path.strip_prefix(self.base.as_str())?.strip_prefix('/').filter(|rest| !rest.is_empty())
    }
}

/// Whether `paths` has `path` or a folder above it.
pub fn contains(paths: &HashSet<String>, path: &str) -> bool {
    paths.contains(path) || path.match_indices('/').any(|(slash, _)| paths.contains(&path[..slash]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_below_a_base() {
        let selector =
            Selector::new(Some(&Selection { paths: vec!["a/b/".into(), "a/c".into()], base: "a".into() }));
        assert_eq!(selector.map("a/b/x"), Some("b/x"));
        assert_eq!(selector.map("a/c"), Some("c"));
        assert_eq!(selector.map("a/cc"), None);
        assert_eq!(selector.map("a"), None);
        assert_eq!(Selector::new(None).map("a/b"), Some("a/b"));
    }
}
