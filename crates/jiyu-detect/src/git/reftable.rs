use std::cmp::Ordering;
use std::io;
use std::path::Path;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Head {
    Symbolic(String),
    Detached,
}

pub(super) fn head(dir: &Path) -> Option<Head> {
    (0..3).find_map(|_| head_in_stack(dir).ok()).flatten()
}

fn head_in_stack(dir: &Path) -> io::Result<Option<Head>> {
    Ok(match in_stack(dir, b"HEAD")? {
        Some(Record::Object) => Some(Head::Detached),
        Some(Record::Symbolic(target)) => Some(Head::Symbolic(target)),
        _ => None,
    })
}

pub(super) fn has_ref(dir: &Path, name: &str) -> Option<bool> {
    (0..3).find_map(|_| ref_in_stack(dir, name).ok()).flatten()
}

fn ref_in_stack(dir: &Path, name: &str) -> io::Result<Option<bool>> {
    Ok(match in_stack(dir, name.as_bytes())? {
        Some(Record::Object | Record::Symbolic(_)) => Some(true),
        Some(_) => Some(false),
        None => None,
    })
}

const BLOCK: u64 = 4096;

fn in_stack(dir: &Path, key: &[u8]) -> io::Result<Option<Record>> {
    if !super::owned(dir) {
        return Ok(None);
    }
    let list = super::read_bounded(&dir.join("tables.list"), super::CONFIG_LIMIT)?;
    let mut left = super::REFTABLE_LIMIT;
    for name in list.lines().rev() {
        if name.is_empty() || name.starts_with('.') || name.contains('/') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "table name outside the stack",
            ));
        }
        let table = super::read_bounded_bytes(&dir.join(name), left)?;
        left = left
            .checked_sub((table.len() as u64).max(BLOCK))
            .ok_or_else(|| io::Error::new(io::ErrorKind::FileTooLarge, "the stack is too large"))?;
        match lookup(&table, key) {
            Some(Record::Absent) => {}
            found => return Ok(found),
        }
    }
    Ok(Some(Record::Absent))
}

#[derive(Debug, PartialEq, Eq)]
enum Record {
    Absent,
    Deleted,
    Object,
    Symbolic(String),
}

#[cfg(test)]
mod bytes;

fn lookup(table: &[u8], key: &[u8]) -> Option<Record> {
    let (header_len, footer_len, hash_len) = match (table.get(..4)?, table.get(4)?) {
        (b"REFT", 1) => (24, 68, 20),
        (b"REFT", 2) => match table.get(24..28)? {
            b"sha1" => (28, 72, 20),
            b"s256" => (28, 72, 32),
            _ => return None,
        },
        _ => return None,
    };
    let end = table.len().checked_sub(footer_len)?;
    let mut start = 0;
    loop {
        let at = if start == 0 { header_len } else { start };
        if at >= end || table.get(at) != Some(&b'r') {
            return Some(Record::Absent);
        }
        let block_end = start.checked_add(uint(table.get(at + 1..at + 4)?))?;
        if block_end <= at + 4 || block_end > end {
            return None;
        }
        let restarts = uint(table.get(block_end - 2..block_end)?);
        let records_end = block_end.checked_sub(2 + 3 * restarts)?;
        let mut reader = Reader {
            bytes: table.get(..records_end)?,
            at: at + 4,
        };
        let mut last = Vec::new();
        while reader.at < records_end {
            let prefix = reader.varint()?;
            let packed = reader.varint()?;
            if prefix > last.len() {
                return None;
            }
            last.truncate(prefix);
            last.extend_from_slice(reader.take(packed >> 3)?);
            reader.varint()?;
            let record = match packed & 7 {
                0 => Record::Deleted,
                1 => {
                    reader.take(hash_len)?;
                    Record::Object
                }
                2 => {
                    reader.take(2 * hash_len)?;
                    Record::Object
                }
                3 => {
                    let len = reader.varint()?;
                    Record::Symbolic(String::from_utf8(reader.take(len)?.to_vec()).ok()?)
                }
                _ => return None,
            };
            match last.as_slice().cmp(key) {
                Ordering::Less => {}
                Ordering::Equal => return Some(record),
                Ordering::Greater => return Some(Record::Absent),
            }
        }
        start = block_end;
        while table.get(start) == Some(&0) {
            start += 1;
        }
    }
}

fn uint(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .fold(0, |value, &byte| (value << 8) | usize::from(byte))
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn byte(&mut self) -> Option<u8> {
        let byte = *self.bytes.get(self.at)?;
        self.at += 1;
        Some(byte)
    }

    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let bytes = self.bytes.get(self.at..self.at.checked_add(len)?)?;
        self.at += len;
        Some(bytes)
    }

    fn varint(&mut self) -> Option<usize> {
        let mut byte = self.byte()?;
        let mut value = usize::from(byte & 0x7f);
        while byte & 0x80 != 0 {
            byte = self.byte()?;
            value = value.checked_add(1)?.checked_mul(0x80)? | usize::from(byte & 0x7f);
        }
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;

    use super::*;

    fn git(dir: &Path, args: &[&str]) -> bool {
        Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .is_ok_and(|status| status.success())
    }

    fn tables(dir: &Path) -> Vec<Vec<u8>> {
        let reftable = dir.join(".git/reftable");
        fs::read_to_string(reftable.join("tables.list"))
            .unwrap()
            .lines()
            .map(|name| fs::read(reftable.join(name)).unwrap())
            .collect()
    }

    #[test]
    fn the_head_git_wrote_is_read_from_either_object_format() {
        let tmp = tempfile::tempdir().unwrap();
        for format in ["sha1", "sha256"] {
            let dir = tmp.path().join(format);
            fs::create_dir(&dir).unwrap();
            let object_format = format!("--object-format={format}");
            if !git(&dir, &["init", "-q", "--ref-format=reftable", &object_format]) {
                return;
            }
            assert!(git(&dir, &["commit", "-q", "--allow-empty", "-m", "init"]));
            assert!(git(&dir, &["checkout", "-q", "-b", "fix/cart"]));
            let reftable = dir.join(".git/reftable");
            assert_eq!(
                head(&reftable),
                Some(Head::Symbolic("refs/heads/fix/cart".to_owned())),
                "{format}"
            );
            assert!(git(&dir, &["checkout", "-q", "--detach"]));
            assert_eq!(head(&reftable), Some(Head::Detached), "{format}");
        }
    }

    #[test]
    fn a_branch_is_there_until_a_newer_table_deletes_it() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        if !git(dir, &["init", "-q", "--ref-format=reftable"]) {
            return;
        }
        assert!(git(dir, &["commit", "-q", "--allow-empty", "-m", "init"]));
        assert!(git(dir, &["branch", "-q", "fix/cart"]));
        let reftable = dir.join(".git/reftable");
        assert_eq!(has_ref(&reftable, "refs/heads/fix/cart"), Some(true));
        assert_eq!(has_ref(&reftable, "refs/heads/main"), Some(true));
        assert_eq!(has_ref(&reftable, "refs/heads/never"), Some(false));

        assert!(git(dir, &["branch", "-q", "-D", "fix/cart"]));
        assert_eq!(has_ref(&reftable, "refs/heads/fix/cart"), Some(false));
        assert_eq!(has_ref(&reftable, "refs/heads/main"), Some(true));
        assert_eq!(has_ref(&dir.join("nowhere"), "refs/heads/main"), None);
    }

    #[test]
    fn a_table_cut_short_or_scribbled_on_never_panics() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        if !git(dir, &["init", "-q", "--ref-format=reftable"]) {
            return;
        }
        assert!(git(dir, &["commit", "-q", "--allow-empty", "-m", "init"]));
        for table in tables(dir) {
            for len in 0..table.len() {
                let _ = lookup(&table[..len], b"HEAD");
            }
            for at in 0..table.len() {
                let mut scribbled = table.clone();
                scribbled[at] ^= 0xff;
                let _ = lookup(&scribbled, b"HEAD");
            }
        }
        assert_eq!(lookup(b"not a reftable at all, just some bytes", b"HEAD"), None);
    }

    fn reftable_repo(dir: &Path) -> Option<std::path::PathBuf> {
        if !git(dir, &["init", "-q", "--ref-format=reftable"]) {
            return None;
        }
        assert!(git(dir, &["commit", "-q", "--allow-empty", "-m", "init"]));
        let reftable = dir.join(".git/reftable");
        assert!(head(&reftable).is_some());
        Some(reftable)
    }

    #[test]
    fn a_table_named_outside_the_stack_is_not_read() {
        let tmp = tempfile::tempdir().unwrap();
        let Some(reftable) = reftable_repo(tmp.path()) else {
            return;
        };
        let list = fs::read_to_string(reftable.join("tables.list")).unwrap();
        let mut escaped = Vec::new();
        for (at, name) in list.lines().enumerate() {
            fs::copy(reftable.join(name), tmp.path().join(format!("outside-{at}.ref"))).unwrap();
            escaped.push(format!("../../outside-{at}.ref"));
        }
        fs::write(reftable.join("tables.list"), escaped.join("\n")).unwrap();
        assert_eq!(head(&reftable), None);
    }

    #[test]
    fn a_stack_is_read_only_up_to_the_size_allowed_for_one_table() {
        let tmp = tempfile::tempdir().unwrap();
        let mut empty = b"REFT\x01".to_vec();
        empty.resize(24 + 68, 0);
        fs::write(tmp.path().join("empty.ref"), &empty).unwrap();
        let stack = |tables: u64| {
            let list: String = (0..tables).map(|_| "empty.ref\n").collect();
            fs::write(tmp.path().join("tables.list"), list).unwrap();
            in_stack(tmp.path(), b"HEAD")
        };
        let fits = super::super::REFTABLE_LIMIT / BLOCK;

        assert_eq!(stack(fits).unwrap(), Some(Record::Absent));
        assert_eq!(
            stack(fits + 1).unwrap_err().kind(),
            io::ErrorKind::FileTooLarge
        );
    }

    #[test]
    fn a_fifo_or_oversized_table_is_refused_without_blocking() {
        let tmp = tempfile::tempdir().unwrap();
        let Some(reftable) = reftable_repo(tmp.path()) else {
            return;
        };
        let list = fs::read_to_string(reftable.join("tables.list")).unwrap();
        let name = list.lines().last().unwrap().to_owned();
        fs::remove_file(reftable.join(&name)).unwrap();
        assert!(
            Command::new("mkfifo")
                .arg(reftable.join(&name))
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(head(&reftable), None);
        fs::remove_file(reftable.join(&name)).unwrap();
        let big = fs::File::create(reftable.join(&name)).unwrap();
        big.set_len(super::super::REFTABLE_LIMIT + 1).unwrap();
        assert_eq!(head(&reftable), None);
        fs::remove_file(reftable.join("tables.list")).unwrap();
        assert!(
            Command::new("mkfifo")
                .arg(reftable.join("tables.list"))
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(head(&reftable), None);
    }
}
