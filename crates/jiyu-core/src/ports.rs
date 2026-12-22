//! Ports tied to a working directory by hand (ADR 0024).
//!
//! Detection reaches a dev server through the command that started it
//! (ADR 0023). Where that cannot work — a port published by Docker, a
//! process of another user, a port forwarded from a virtual machine — the
//! user says "this port, here" and jiyu takes their word for it.
//!
//! What is kept is the port and the directory, never the name: the name is
//! built from the directory each time, so switching branches moves the URL
//! as it does for a detected server.
//!
//! The table itself is here, under the core, because the core owns it: one
//! writer, so that two `jiyu register` commands at once cannot each write
//! over what the other wrote. Reading and writing the file it lives in is
//! the daemon's (`jiyu::registered`).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::view::PortChange;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ports<D = PathBuf> {
    #[serde(default)]
    pub ports: Vec<Entry<D>>,
}

impl Default for Ports {
    fn default() -> Self {
        Self { ports: Vec::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry<D = PathBuf> {
    pub port: u16,
    pub dir: D,
}

impl<D: PartialEq> Ports<D> {
    pub fn get(&self, port: u16) -> Option<&Entry<D>> {
        self.ports.iter().find(|entry| entry.port == port)
    }

    pub fn add(&mut self, port: u16, dir: D) -> Option<D> {
        if let Some(entry) = self.ports.iter_mut().find(|entry| entry.port == port) {
            let was = std::mem::replace(&mut entry.dir, dir);
            return (was != entry.dir).then_some(was);
        }
        let at = self
            .ports
            .binary_search_by_key(&port, |entry| entry.port)
            .unwrap_or_else(|at| at);
        self.ports.insert(at, Entry { port, dir });
        None
    }

    pub fn remove(&mut self, port: u16) -> Option<Entry<D>> {
        let at = self.ports.iter().position(|entry| entry.port == port)?;
        Some(self.ports.remove(at))
    }

    pub fn remove_all_in<Q: ?Sized>(&mut self, dir: &Q) -> Vec<Entry<D>>
    where
        D: PartialEq<Q>,
    {
        let mut gone = Vec::new();
        self.remove_all_in_into(dir, |entry| gone.push(entry));
        gone
    }

    fn remove_all_in_into<Q: ?Sized>(&mut self, dir: &Q, mut sink: impl FnMut(Entry<D>))
    where
        D: PartialEq<Q>,
    {
        let mut at = 0;
        while at < self.ports.len() {
            if self.ports[at].dir == *dir {
                sink(self.ports.remove(at));
            } else {
                at += 1;
            }
        }
    }
}

impl Ports {
    pub fn apply(&mut self, change: PortChange) {
        match change {
            PortChange::Tie { port, dir } => {
                self.add(port, dir);
            }
            PortChange::Untie { port } => {
                self.remove(port);
            }
            PortChange::UntieAll { dir } => {
                self.remove_all_in(&dir);
            }
        }
    }
}

#[cfg(kani)]
mod verification {
    use super::*;

    const TIED: usize = 3;

    type Proved = Ports<u8>;

    fn any_dir() -> u8 {
        kani::any()
    }

    fn invariant(ports: &Proved) -> bool {
        ports.ports.windows(2).all(|pair| pair[0].port < pair[1].port)
    }

    fn any_ports() -> Proved {
        let mut ports = Proved { ports: Vec::new() };
        let len: usize = kani::any();
        kani::assume(len <= TIED);
        for _ in 0..len {
            ports.ports.push(Entry {
                port: kani::any(),
                dir: any_dir(),
            });
        }
        kani::assume(invariant(&ports));
        ports
    }

    fn others_kept(before: &Proved, after: &Proved, port: u16) -> bool {
        before
            .ports
            .iter()
            .filter(|entry| entry.port != port)
            .all(|entry| after.get(entry.port) == Some(entry))
            && after
                .ports
                .iter()
                .filter(|entry| entry.port != port)
                .all(|entry| before.get(entry.port) == Some(entry))
    }

    #[kani::proof]
    #[kani::unwind(6)]
    #[kani::solver(minisat)]
    fn add_keeps_the_invariant() {
        let mut ports = any_ports();
        let before = ports.clone();
        let port: u16 = kani::any();
        let dir = any_dir();

        let was = ports.add(port, dir.clone());

        assert!(invariant(&ports));
        assert!(ports.get(port).is_some_and(|entry| entry.dir == dir));
        assert!(others_kept(&before, &ports, port));
        match before.get(port) {
            None => assert!(was.is_none() && ports.ports.len() == before.ports.len() + 1),
            Some(old) => {
                assert!(ports.ports.len() == before.ports.len());
                assert!(was == (old.dir != dir).then(|| old.dir.clone()));
            }
        }
    }

    #[kani::proof]
    #[kani::unwind(6)]
    #[kani::solver(minisat)]
    fn remove_keeps_the_invariant_and_frees_what_it_held() {
        let mut ports = any_ports();
        let before = ports.clone();
        let port: u16 = kani::any();

        let gone = ports.remove(port);

        assert!(invariant(&ports));
        assert!(ports.get(port).is_none());
        assert!(others_kept(&before, &ports, port));
        assert!(gone.as_ref() == before.get(port));
        assert!(ports.ports.len() + usize::from(gone.is_some()) == before.ports.len());
    }

    #[kani::proof]
    #[kani::unwind(6)]
    #[kani::solver(minisat)]
    fn remove_all_in_keeps_the_invariant_and_frees_what_it_held() {
        let mut ports = any_ports();
        let before = ports.clone();
        let dir = any_dir();

        let mut gone = 0;
        ports.remove_all_in_into(&dir, |entry| {
            assert!(entry.dir == dir && before.get(entry.port) == Some(&entry));
            gone += 1;
        });

        assert!(invariant(&ports));
        assert!(
            before
                .ports
                .iter()
                .all(|entry| (entry.dir == dir) != (ports.get(entry.port) == Some(entry)))
        );
        assert!(ports.ports.len() + gone == before.ports.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn a_port_is_tied_to_one_directory_at_a_time() {
        let mut ports = Ports::default();
        assert_eq!(ports.add(5173, "/src/shop".into()), None);
        assert_eq!(ports.add(5173, "/src/shop".into()), None, "the same tie again");
        assert_eq!(
            ports.add(5173, "/src/blog".into()),
            Some(PathBuf::from("/src/shop")),
            "tying it elsewhere says where it was"
        );
        assert_eq!(ports.get(5173).unwrap().dir, Path::new("/src/blog"));
    }

    #[test]
    fn ports_are_untied_one_by_one_or_by_directory() {
        let mut ports = Ports::default();
        ports.add(3000, "/src/shop".into());
        ports.add(5173, "/src/shop".into());
        ports.add(8080, "/src/blog".into());

        assert_eq!(ports.remove(3000).unwrap().port, 3000);
        assert_eq!(ports.remove(3000), None);

        let gone = ports.remove_all_in(Path::new("/src/shop"));
        assert_eq!(gone.len(), 1);
        assert_eq!(ports.ports.len(), 1);
        assert_eq!(ports.ports[0].port, 8080);
    }

    #[test]
    fn ports_are_kept_in_order() {
        let mut ports = Ports::default();
        ports.add(8080, "/src/blog".into());
        ports.add(3000, "/src/shop".into());
        ports.add(5173, "/src/docs".into());
        ports.add(9000, "/src/docs".into());
        assert_eq!(
            ports.ports.iter().map(|e| e.port).collect::<Vec<_>>(),
            [3000, 5173, 8080, 9000]
        );
    }
}
