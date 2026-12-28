use super::{Head, Record, has_ref, head, lookup};

enum Value<'a> {
    Deletion,
    Object,
    Peeled,
    Symbolic(&'a str),
}

struct Format {
    header: Vec<u8>,
    footer_len: usize,
    hash_len: usize,
}

fn version_1() -> Format {
    let mut header = b"REFT\x01".to_vec();
    header.resize(24, 0);
    Format {
        header,
        footer_len: 68,
        hash_len: 20,
    }
}

fn version_2(hash_id: [u8; 4], hash_len: usize) -> Format {
    let mut header = b"REFT\x02".to_vec();
    header.resize(24, 0);
    header.extend_from_slice(&hash_id);
    Format {
        header,
        footer_len: 72,
        hash_len,
    }
}

fn varint(mut value: usize) -> Vec<u8> {
    let mut bytes = vec![u8::try_from(value & 0x7f).unwrap()];
    value >>= 7;
    while value != 0 {
        value -= 1;
        bytes.push(0x80 | u8::try_from(value & 0x7f).unwrap());
        value >>= 7;
    }
    bytes.reverse();
    bytes
}

fn records(refs: &[(&str, Value)], hash_len: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut last: &[u8] = b"";
    for (name, value) in refs {
        let name = name.as_bytes();
        let prefix = last.iter().zip(name).take_while(|(a, b)| a == b).count();
        let suffix = &name[prefix..];
        let kind = match value {
            Value::Deletion => 0,
            Value::Object => 1,
            Value::Peeled => 2,
            Value::Symbolic(_) => 3,
        };
        out.extend(varint(prefix));
        out.extend(varint(suffix.len() << 3 | kind));
        out.extend_from_slice(suffix);
        out.extend(varint(0));
        match value {
            Value::Deletion => {}
            Value::Object => out.extend(vec![0xab; hash_len]),
            Value::Peeled => out.extend(vec![0xcd; 2 * hash_len]),
            Value::Symbolic(target) => {
                out.extend(varint(target.len()));
                out.extend_from_slice(target.as_bytes());
            }
        }
        last = name;
    }
    out
}

fn block(kind: u8, offset: usize, counted_from: usize, body: &[u8], restarts: usize) -> Vec<u8> {
    let first_record = u32::try_from(offset + 4).unwrap().to_be_bytes();
    let len = offset - counted_from + 4 + body.len() + 3 * restarts + 2;
    let mut out = vec![kind];
    out.extend_from_slice(&u32::try_from(len).unwrap().to_be_bytes()[1..]);
    out.extend_from_slice(body);
    for _ in 0..restarts {
        out.extend_from_slice(&first_record[1..]);
    }
    out.extend_from_slice(&u16::try_from(restarts).unwrap().to_be_bytes());
    out
}

struct Block<'a> {
    kind: u8,
    refs: Vec<(&'a str, Value<'a>)>,
    restarts: usize,
    padding: usize,
}

fn refs<'a>(refs: Vec<(&'a str, Value<'a>)>) -> Block<'a> {
    Block {
        kind: b'r',
        refs,
        restarts: 1,
        padding: 0,
    }
}

fn table(format: &Format, blocks: &[Block]) -> Vec<u8> {
    let mut out = format.header.clone();
    for (n, each) in blocks.iter().enumerate() {
        let offset = out.len();
        let counted_from = if n == 0 { 0 } else { offset };
        let body = records(&each.refs, format.hash_len);
        out.extend(block(each.kind, offset, counted_from, &body, each.restarts));
        out.extend(vec![0; each.padding]);
    }
    out.extend(vec![0; format.footer_len]);
    out
}

fn head_on(target: &str) -> Record {
    Record::Symbolic(target.to_owned())
}

#[test]
fn a_symbolic_head_is_read_from_a_version_1_table() {
    let main = table(
        &version_1(),
        &[refs(vec![
            ("HEAD", Value::Symbolic("refs/heads/main")),
            ("refs/heads/main", Value::Object),
        ])],
    );
    assert_eq!(lookup(&main, b"HEAD"), Some(head_on("refs/heads/main")));
    assert_eq!(lookup(&main, b"refs/heads/main"), Some(Record::Object));
    assert_eq!(lookup(&main, b"A"), Some(Record::Absent), "before the first name");
    assert_eq!(
        lookup(&main, b"refs/tags/v1"),
        Some(Record::Absent),
        "after the last name"
    );
}

#[test]
fn the_size_of_a_hash_comes_from_the_version_and_the_hash_id() {
    for format in [version_1(), version_2(*b"sha1", 20), version_2(*b"s256", 32)] {
        let hashes = table(
            &format,
            &[refs(vec![
                ("A", Value::Object),
                ("B", Value::Peeled),
                ("HEAD", Value::Symbolic("refs/heads/fix/cart")),
            ])],
        );
        assert_eq!(
            lookup(&hashes, b"HEAD"),
            Some(head_on("refs/heads/fix/cart")),
            "{:?}",
            &format.header[..5]
        );
    }

    let unknown = table(&version_2(*b"md5\0", 16), &[refs(vec![("HEAD", Value::Object)])]);
    assert_eq!(lookup(&unknown, b"HEAD"), None, "an unknown hash");
    let mut later = table(&version_1(), &[refs(vec![("HEAD", Value::Object)])]);
    later[4] = 3;
    assert_eq!(lookup(&later, b"HEAD"), None, "an unknown version");
}

#[test]
fn a_deleted_head_reads_as_deleted() {
    let deleted = table(&version_1(), &[refs(vec![("HEAD", Value::Deletion)])]);
    assert_eq!(lookup(&deleted, b"HEAD"), Some(Record::Deleted));
}

#[test]
fn a_name_is_read_on_top_of_the_prefix_it_shares_with_the_one_before() {
    let branches = table(
        &version_1(),
        &[refs(vec![
            ("refs/heads/fix", Value::Object),
            ("refs/heads/fix/cart", Value::Symbolic("refs/heads/main")),
            ("refs/heads/main", Value::Peeled),
            ("refs/tags/v1", Value::Object),
        ])],
    );
    assert_eq!(lookup(&branches, b"refs/heads/main"), Some(Record::Object));
    assert_eq!(
        lookup(&branches, b"refs/heads/fix/cart"),
        Some(head_on("refs/heads/main"))
    );
    assert_eq!(lookup(&branches, b"refs/heads/feat"), Some(Record::Absent));
    assert_eq!(lookup(&branches, b"refs/tags/v1"), Some(Record::Object));
}

#[test]
fn a_long_name_and_a_long_target_are_read_through_varints_and_lengths_of_several_bytes() {
    let long_branch = format!("refs/heads/{}", "x".repeat(300));
    let long_name = "refs/heads/a-branch-name-longer-than-sixteen-bytes";
    let long = table(
        &version_1(),
        &[refs(vec![
            ("HEAD", Value::Symbolic(&long_branch)),
            (long_name, Value::Object),
        ])],
    );
    assert!(long.len() > 0x100, "the block is longer than one byte can say");
    assert_eq!(lookup(&long, b"HEAD"), Some(head_on(&long_branch)));
    assert_eq!(lookup(&long, long_name.as_bytes()), Some(Record::Object));
}

#[test]
fn a_name_in_a_later_block_is_found_past_the_padding_and_the_restarts() {
    let mut first = refs(vec![("A", Value::Object), ("B", Value::Peeled)]);
    first.restarts = 2;
    first.padding = 5;
    let mut second = refs(vec![("HEAD", Value::Symbolic("refs/heads/main"))]);
    second.restarts = 3;
    let blocks = table(&version_1(), &[first, second]);
    assert_eq!(lookup(&blocks, b"HEAD"), Some(head_on("refs/heads/main")));
    assert_eq!(lookup(&blocks, b"refs/heads/main"), Some(Record::Absent));
}

#[test]
fn the_refs_end_where_a_block_of_another_kind_begins() {
    let mut logs = refs(vec![("HEAD", Value::Symbolic("refs/heads/log"))]);
    logs.kind = b'g';
    let mixed = table(&version_1(), &[refs(vec![("A", Value::Object)]), logs]);
    assert_eq!(lookup(&mixed, b"HEAD"), Some(Record::Absent));
}

#[test]
fn a_block_that_claims_to_hold_nothing_or_more_than_the_table_is_refused() {
    let mut empty = table(
        &version_1(),
        &[
            refs(vec![("A", Value::Object)]),
            refs(vec![("HEAD", Value::Object)]),
        ],
    );
    let second = empty.iter().rposition(|&byte| byte == b'r').unwrap();
    empty[second + 1..second + 4].copy_from_slice(&[0, 0, 4]);
    assert_eq!(lookup(&empty, b"HEAD"), None);

    let mut past = table(&version_1(), &[refs(vec![("HEAD", Value::Object)])]);
    past[25..28].copy_from_slice(&[0, 0x10, 0]);
    assert_eq!(lookup(&past, b"HEAD"), None);
}

#[test]
fn the_head_is_read_from_the_newest_table_that_names_it() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let write = |name: &str, refs_in_it: Vec<(&str, Value)>| {
        std::fs::write(dir.join(name), table(&version_1(), &[refs(refs_in_it)])).unwrap();
    };
    let stack = |names: &[&str]| std::fs::write(dir.join("tables.list"), names.join("\n")).unwrap();
    write(
        "0x01-0x01.ref",
        vec![("HEAD", Value::Symbolic("refs/heads/main"))],
    );
    write("0x02-0x02.ref", vec![("refs/heads/fix", Value::Object)]);
    stack(&["0x01-0x01.ref", "0x02-0x02.ref"]);
    assert_eq!(head(dir), Some(Head::Symbolic("refs/heads/main".to_owned())));

    write("0x03-0x03.ref", vec![("HEAD", Value::Object)]);
    stack(&["0x01-0x01.ref", "0x02-0x02.ref", "0x03-0x03.ref"]);
    assert_eq!(head(dir), Some(Head::Detached));

    write("0x04-0x04.ref", vec![("HEAD", Value::Deletion)]);
    stack(&["0x01-0x01.ref", "0x04-0x04.ref"]);
    assert_eq!(head(dir), None);
}

#[test]
fn a_ref_is_there_unless_the_stack_says_it_was_deleted_or_never_held_it() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let padded = Block {
        padding: 2 * 1024 * 1024,
        ..refs(vec![
            ("HEAD", Value::Symbolic("refs/heads/main")),
            ("refs/heads/fix", Value::Object),
            ("refs/heads/main", Value::Object),
        ])
    };
    std::fs::write(dir.join("0x01-0x01.ref"), table(&version_1(), &[padded])).unwrap();
    std::fs::write(dir.join("tables.list"), "0x01-0x01.ref\n").unwrap();
    assert_eq!(has_ref(dir, "HEAD"), Some(true));
    assert_eq!(has_ref(dir, "refs/heads/fix"), Some(true));
    assert_eq!(has_ref(dir, "refs/heads/gone"), Some(false));

    let deletion = refs(vec![("refs/heads/fix", Value::Deletion)]);
    std::fs::write(dir.join("0x02-0x02.ref"), table(&version_1(), &[deletion])).unwrap();
    std::fs::write(dir.join("tables.list"), "0x01-0x01.ref\n0x02-0x02.ref\n").unwrap();
    assert_eq!(has_ref(dir, "refs/heads/fix"), Some(false));
    assert_eq!(has_ref(dir, "refs/heads/main"), Some(true));
}

#[test]
fn a_table_is_read_only_from_inside_the_stack() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("reftable");
    std::fs::create_dir_all(dir.join("below")).unwrap();
    let held = table(&version_1(), &[refs(vec![("HEAD", Value::Object)])]);
    for name in ["0x01-0x01.ref", ".hidden.ref", "below/0x01-0x01.ref"] {
        std::fs::write(dir.join(name), &held).unwrap();
    }
    std::fs::write(tmp.path().join("beside.ref"), &held).unwrap();
    let head_of = |name: &str| {
        std::fs::write(dir.join("tables.list"), format!("{name}\n")).unwrap();
        head(&dir)
    };
    assert_eq!(head_of("0x01-0x01.ref"), Some(Head::Detached));
    for name in [".hidden.ref", "below/0x01-0x01.ref", "../beside.ref"] {
        assert_eq!(head_of(name), None, "{name}");
    }
}
