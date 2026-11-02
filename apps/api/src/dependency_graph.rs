//! Cross-package dependency graph (P4, ADR 0008): finding loops that span
//! packages and plans. Mirrors `internal/batch/crosspackage.go` in the
//! orchestrator, which runs the same check when a package is admitted; the
//! API runs it when a plan is published.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

/// A dependency key at a version, `customers@1`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DepRef {
    pub key: String,
    pub version: String,
}

impl DepRef {
    pub fn new(key: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            version: version.into(),
        }
    }

    /// "What sibling `node` provides": binds an in-plan or in-package edge to
    /// that sibling only, never to another provider of the same key.
    pub fn scoped(node: &str, r: &DepRef) -> Self {
        Self::new(format!("@{node}#{}", r.key), r.version.clone())
    }

    pub fn is_scoped(&self) -> bool {
        self.key.starts_with('@')
    }
}

impl std::fmt::Display for DepRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let key = match self.key.find('#') {
            Some(i) if self.is_scoped() => &self.key[i + 1..],
            _ => &self.key,
        };
        write!(f, "{key}@{}", self.version)
    }
}

/// A unit of work: a plan step or a package file.
#[derive(Debug, Clone)]
pub struct WorkNode {
    pub id: String,
    pub requires: Vec<DepRef>,
    pub provides: Vec<DepRef>,
    /// Part of what is being published or admitted; only loops through a
    /// new node are reported.
    pub is_new: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Cycle {
    pub path: Vec<String>,
    /// "B requires x@1, provided by A", one per hop.
    pub edges: Vec<String>,
}

impl Cycle {
    pub fn message(&self) -> String {
        format!(
            "cross-package dependency cycle: {}. Nothing in this loop can ever start; change the plans or manifests so one side no longer requires the other",
            self.edges.join("; ")
        )
    }
}

/// Finds a loop through at least one new node. An edge runs from a provider
/// to every node requiring what it provides, unless `satisfied` says the
/// requirement is already met by a qualified completion.
pub fn find_cycle(nodes: &[WorkNode], mut satisfied: impl FnMut(&DepRef) -> bool) -> Option<Cycle> {
    let mut providers: HashMap<&DepRef, Vec<&str>> = HashMap::new();
    for n in nodes {
        for p in &n.provides {
            providers.entry(p).or_default().push(&n.id);
        }
    }
    let mut met: HashMap<DepRef, bool> = HashMap::new();
    // children[provider] = (dependent, requirement)
    let mut children: BTreeMap<&str, Vec<(&str, &DepRef)>> = BTreeMap::new();
    for n in nodes {
        for r in &n.requires {
            let ok = *met.entry(r.clone()).or_insert_with(|| satisfied(r));
            if ok {
                continue;
            }
            for p in providers.get(r).map(Vec::as_slice).unwrap_or(&[]) {
                if *p != n.id {
                    children.entry(p).or_default().push((&n.id, r));
                }
            }
        }
    }
    for c in children.values_mut() {
        c.sort_by(|a, b| a.0.cmp(b.0));
    }
    let is_new: HashMap<&str, bool> = nodes.iter().map(|n| (n.id.as_str(), n.is_new)).collect();
    let mut ids: Vec<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
    ids.sort();
    ids.dedup();

    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        White,
        Grey,
        Black,
    }
    struct Search<'a> {
        children: &'a BTreeMap<&'a str, Vec<(&'a str, &'a DepRef)>>,
        is_new: &'a HashMap<&'a str, bool>,
        mark: HashMap<&'a str, Mark>,
        stack: Vec<&'a str>,
        hops: Vec<&'a DepRef>,
    }
    impl<'a> Search<'a> {
        fn visit(&mut self, id: &'a str) -> Option<Cycle> {
            self.mark.insert(id, Mark::Grey);
            self.stack.push(id);
            let kids = self.children.get(id).cloned().unwrap_or_default();
            for (to, r) in kids {
                match self.mark.get(to).copied().unwrap_or(Mark::White) {
                    Mark::White => {
                        self.hops.push(r);
                        if let Some(c) = self.visit(to) {
                            return Some(c);
                        }
                        self.hops.pop();
                    }
                    Mark::Grey => {
                        let k = self
                            .stack
                            .iter()
                            .position(|s| *s == to)
                            .expect("grey node is on the stack");
                        let path: Vec<&str> = self.stack[k..].to_vec();
                        if !path
                            .iter()
                            .any(|p| self.is_new.get(p).copied().unwrap_or(false))
                        {
                            continue;
                        }
                        let mut hops: Vec<&DepRef> = self.hops[k..].to_vec();
                        hops.push(r);
                        let edges = (0..path.len())
                            .map(|i| {
                                let next = path[(i + 1) % path.len()];
                                format!("{next} requires {}, provided by {}", hops[i], path[i])
                            })
                            .collect();
                        return Some(Cycle {
                            path: path.into_iter().map(String::from).collect(),
                            edges,
                        });
                    }
                    Mark::Black => {}
                }
            }
            self.stack.pop();
            self.mark.insert(id, Mark::Black);
            None
        }
    }
    let mut search = Search {
        children: &children,
        is_new: &is_new,
        mark: HashMap::new(),
        stack: Vec::new(),
        hops: Vec::new(),
    };
    for id in ids {
        if search.mark.get(id).copied().unwrap_or(Mark::White) == Mark::White {
            if let Some(c) = search.visit(id) {
                return Some(c);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(
        id: &str,
        requires: &[(&str, &str)],
        provides: &[(&str, &str)],
        is_new: bool,
    ) -> WorkNode {
        WorkNode {
            id: id.into(),
            requires: requires.iter().map(|(k, v)| DepRef::new(*k, *v)).collect(),
            provides: provides.iter().map(|(k, v)| DepRef::new(*k, *v)).collect(),
            is_new,
        }
    }

    #[test]
    fn finds_a_loop_across_plans_and_explains_it() {
        let nodes = vec![
            node(
                "plan billing/accounts",
                &[("orders", "1")],
                &[("accounts", "1")],
                true,
            ),
            node(
                "plan sales/orders",
                &[("accounts", "1")],
                &[("orders", "1")],
                false,
            ),
        ];
        let c = find_cycle(&nodes, |_| false).expect("loop");
        assert_eq!(c.path.len(), 2);
        let msg = c.message();
        assert!(
            msg.contains(
                "plan sales/orders requires accounts@1, provided by plan billing/accounts"
            ),
            "{msg}"
        );
        assert!(
            msg.contains("plan billing/accounts requires orders@1, provided by plan sales/orders"),
            "{msg}"
        );
    }

    #[test]
    fn a_met_requirement_breaks_the_loop_and_old_loops_are_ignored() {
        let nodes = vec![
            node(
                "plan billing/accounts",
                &[("orders", "1")],
                &[("accounts", "1")],
                true,
            ),
            node(
                "plan sales/orders",
                &[("accounts", "1")],
                &[("orders", "1")],
                false,
            ),
        ];
        assert_eq!(find_cycle(&nodes, |r| r.key == "orders"), None);
        let old = vec![
            node("package a/x", &[("y", "1")], &[("x", "1")], false),
            node("package b/y", &[("x", "1")], &[("y", "1")], false),
            node("plan p/z", &[("x", "1")], &[("z", "1")], true),
        ];
        assert_eq!(
            find_cycle(&old, |_| false),
            None,
            "a loop the new plan is not part of is not its problem"
        );
    }

    #[test]
    fn scoped_edges_bind_to_their_sibling_only() {
        // plan billing: contacts waits for its own accounts step. Another plan
        // also provides accounts@1 and waits for contacts@1: no loop, because
        // billing/contacts waits for billing/accounts, not sales/accounts.
        let own = DepRef::new("accounts", "1");
        let nodes = vec![
            WorkNode {
                id: "plan billing/accounts".into(),
                requires: vec![],
                provides: vec![own.clone(), DepRef::scoped("plan billing/accounts", &own)],
                is_new: true,
            },
            WorkNode {
                id: "plan billing/contacts".into(),
                requires: vec![DepRef::scoped("plan billing/accounts", &own)],
                provides: vec![DepRef::new("contacts", "1")],
                is_new: true,
            },
            node(
                "plan sales/accounts",
                &[("contacts", "1")],
                &[("accounts", "1")],
                false,
            ),
        ];
        assert_eq!(find_cycle(&nodes, |_| false), None);
        assert_eq!(DepRef::scoped("plan x/y", &own).to_string(), "accounts@1");
    }
}
