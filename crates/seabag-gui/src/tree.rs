//! The entries of an archive as a tree of folders.

use std::{cmp::Ordering, collections::HashMap};

use seabag_engine::proto::{Entry, EntryKind};

pub type Id = u32;

/// The top level. It always exists.
pub const ROOT: Id = 0;

/// More results than anybody reads.
const FOUND_MAX: usize = 5000;

#[derive(Debug)]
pub struct Node {
    pub name: String,
    pub parent: Id,
    /// Without a path when the folder is not in the archive itself, see [`Tree::path`].
    pub entry: Entry,
    pub children: Vec<Id>,
    /// Content of a folder, everything below included.
    pub total: u64,
}

#[derive(Debug)]
pub struct Tree {
    nodes: Vec<Node>,
    /// Folders by the folder they are in and their name. Whole paths would need far too much memory for deep trees.
    folders: HashMap<(Id, String), Id>,
    /// The folder of the last entry. The next one is mostly in there as well.
    last: (String, Id),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Column {
    #[default]
    Name,
    Size,
    Modified,
}

impl Default for Tree {
    fn default() -> Tree {
        let root = Node {
            name: String::new(),
            parent: ROOT,
            entry: Entry { kind: EntryKind::Folder, ..Entry::default() },
            children: Vec::new(),
            total: 0,
        };
        Tree { nodes: vec![root], folders: HashMap::new(), last: (String::new(), ROOT) }
    }
}

impl Tree {
    pub fn add(&mut self, entry: Entry) {
        if entry.kind == EntryKind::Folder {
            // It may have been made up for an entry inside of it.
            let id = self.folder(&entry.path);
            self.nodes[id as usize].entry = entry;
            return;
        }
        let (parent, name) = entry.path.rsplit_once('/').unwrap_or(("", &entry.path));
        let name = name.to_owned();
        let parent = self.folder(parent);
        let size = entry.size.unwrap_or(0);
        self.push(Node { name, parent, entry, children: Vec::new(), total: size });
        let mut at = parent;
        loop {
            let node = &mut self.nodes[at as usize];
            node.total = node.total.saturating_add(size);
            if at == ROOT {
                break;
            }
            at = node.parent;
        }
    }

    fn push(&mut self, node: Node) -> Id {
        let id = self.nodes.len() as Id;
        self.nodes[node.parent as usize].children.push(id);
        self.nodes.push(node);
        id
    }

    /// Find a folder or make it up: many archives do not store folders.
    fn folder(&mut self, path: &str) -> Id {
        if self.last.0 == path {
            return self.last.1;
        }
        let mut at = ROOT;
        for name in path.split('/').filter(|name| !name.is_empty()) {
            let key = (at, name.to_owned());
            at = match self.folders.get(&key) {
                Some(id) => *id,
                None => {
                    let entry = Entry { kind: EntryKind::Folder, ..Entry::default() };
                    let id = self.push(Node {
                        name: key.1.clone(),
                        parent: at,
                        entry,
                        children: Vec::new(),
                        total: 0,
                    });
                    self.folders.insert(key, id);
                    id
                }
            };
        }
        self.last = (path.to_owned(), at);
        at
    }

    pub fn node(&self, id: Id) -> &Node {
        &self.nodes[id as usize]
    }

    pub fn is_folder(&self, id: Id) -> bool {
        self.node(id).entry.kind == EntryKind::Folder
    }

    pub fn find_folder(&self, path: &str) -> Option<Id> {
        let mut names = path.split('/').filter(|name| !name.is_empty());
        names.try_fold(ROOT, |at, name| self.folders.get(&(at, name.to_owned())).copied())
    }

    /// Path inside of the archive, empty for the top level.
    pub fn path(&self, id: Id) -> String {
        let node = self.node(id);
        if !node.entry.path.is_empty() {
            return node.entry.path.clone();
        }
        let names: Vec<&str> = self.ancestry(id).into_iter().map(|id| self.node(id).name.as_str()).collect();
        names.join("/")
    }

    /// Everything that is not a folder.
    pub fn files(&self) -> usize {
        self.nodes.len() - self.folders.len() - 1
    }

    /// The folders from the top level down to `id`, without the top level itself.
    pub fn ancestry(&self, id: Id) -> Vec<Id> {
        let mut path = Vec::new();
        let mut at = id;
        while at != ROOT {
            path.push(at);
            at = self.node(at).parent;
        }
        path.reverse();
        path
    }

    /// Everything whose name contains `text`, below the whole archive.
    pub fn search(&self, text: &str) -> Vec<Id> {
        let text = text.to_lowercase();
        let found =
            (1..self.nodes.len() as Id).filter(|id| self.node(*id).name.to_lowercase().contains(&text));
        found.take(FOUND_MAX).collect()
    }

    /// Folders first, then by the column, then by name.
    pub fn compare(&self, a: Id, b: Id, column: Column, descending: bool) -> Ordering {
        let (first, second) = (self.node(a), self.node(b));
        let kind = self.is_folder(b).cmp(&self.is_folder(a));
        let names = || compare_names(&first.name, &second.name);
        let order = match column {
            Column::Name => names(),
            Column::Size => first.total.cmp(&second.total).then_with(names),
            Column::Modified => first.entry.modified.cmp(&second.entry.modified).then_with(names),
        };
        kind.then(if descending { order.reverse() } else { order })
    }
}

/// The way people sort: without case, and `file 2` before `file 10`.
fn compare_names(a: &str, b: &str) -> Ordering {
    let (mut first, mut second) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (first.peek().copied(), second.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let order = compare_numbers(&number(&mut first), &number(&mut second));
                if order.is_ne() {
                    return order;
                }
            }
            (Some(x), Some(y)) => {
                let order = x.to_lowercase().cmp(y.to_lowercase());
                if order.is_ne() {
                    return order;
                }
                first.next();
                second.next();
            }
        }
    }
}

/// The digits of a number without leading zeros.
fn number(letters: &mut std::iter::Peekable<std::str::Chars>) -> String {
    let mut digits = String::new();
    while let Some(digit) = letters.next_if(char::is_ascii_digit) {
        if digit != '0' || !digits.is_empty() {
            digits.push(digit);
        }
    }
    digits
}

fn compare_numbers(a: &str, b: &str) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, size: u64) -> Entry {
        Entry { path: path.into(), size: Some(size), ..Entry::default() }
    }

    fn names(tree: &Tree, ids: &[Id]) -> Vec<String> {
        ids.iter().map(|id| tree.node(*id).name.clone()).collect()
    }

    #[test]
    fn makes_up_missing_folders() {
        let mut tree = Tree::default();
        tree.add(file("a/b/c.txt", 5));
        tree.add(Entry { path: "a".into(), kind: EntryKind::Folder, modified: Some(7), ..Entry::default() });
        tree.add(file("a/d.txt", 2));
        assert_eq!(names(&tree, &tree.node(ROOT).children), ["a"]);
        let a = tree.find_folder("a").unwrap();
        assert_eq!(tree.find_folder("a/b").map(|id| tree.path(id)).as_deref(), Some("a/b"));
        assert_eq!((tree.find_folder("a/x"), tree.find_folder("")), (None, Some(ROOT)));
        assert_eq!(tree.node(a).entry.modified, Some(7));
        assert_eq!(tree.node(a).total, 7);
        assert_eq!(names(&tree, &tree.node(a).children), ["b", "d.txt"]);
        assert_eq!(tree.find_folder("a/b").map(|id| tree.ancestry(id)).unwrap().len(), 2);
        assert_eq!(tree.files(), 2);
        assert_eq!(names(&tree, &tree.search("C.T")), ["c.txt"]);
    }

    #[test]
    fn deep_paths_do_not_overflow_the_stack() {
        let mut tree = Tree::default();
        tree.add(file(&format!("{}f", "d/".repeat(100_000)), 1));
        assert_eq!(tree.files(), 1);
    }

    #[test]
    fn sorts_like_people_do() {
        let mut names = vec!["file 10", "File 2", "file 02b", "a", "B", "file 2"];
        names.sort_by(|a, b| compare_names(a, b));
        assert_eq!(names, ["a", "B", "File 2", "file 2", "file 02b", "file 10"]);
        let mut tree = Tree::default();
        for (name, size) in [("z", 1), ("folder/x", 100), ("y", 3)] {
            tree.add(file(name, size));
        }
        let mut ids = tree.node(ROOT).children.clone();
        ids.sort_by(|a, b| tree.compare(*a, *b, Column::Size, true));
        assert_eq!(
            ids.iter().map(|id| tree.node(*id).name.as_str()).collect::<Vec<_>>(),
            ["folder", "y", "z"]
        );
    }
}
