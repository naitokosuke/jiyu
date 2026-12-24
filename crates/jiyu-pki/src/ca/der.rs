use super::Der;

fn read(bytes: &[u8]) -> Option<(u8, Vec<u8>, Vec<u8>)> {
    Der::read(bytes).map(|der| (der.tag, der.content.to_vec(), der.rest.to_vec()))
}

#[test]
fn a_short_length_is_read_from_the_byte_after_the_tag() {
    assert_eq!(read(&[0x04, 0x02, 1, 2, 9]), Some((0x04, vec![1, 2], vec![9])));
    assert_eq!(read(&[0x04, 0x7f]), None, "content shorter than its length");
    let longest_short = [[0x04, 0x7f].as_slice(), &[7; 0x7f]].concat();
    assert_eq!(
        read(&longest_short).map(|(_, content, _)| content.len()),
        Some(0x7f)
    );
}

#[test]
fn a_long_length_takes_one_to_four_bytes_after_its_count() {
    let one = [[0x04, 0x81, 0x80].as_slice(), &[1; 0x80]].concat();
    assert_eq!(read(&one).map(|(_, content, _)| content.len()), Some(0x80));
    let two = [[0x04, 0x82, 0x01, 0x00].as_slice(), &[2; 0x100]].concat();
    assert_eq!(read(&two).map(|(_, content, _)| content.len()), Some(0x100));
    assert_eq!(
        read(&[0x04, 0x84, 0, 0, 0, 2, 5, 6]),
        Some((0x04, vec![5, 6], vec![]))
    );
    assert_eq!(
        read(&[0x04, 0x81, 0x00]),
        Some((0x04, vec![], vec![])),
        "the count's bytes are all there"
    );
}

#[test]
fn an_indefinite_or_oversized_or_cut_length_is_refused() {
    let indefinite = [[0x30, 0x80].as_slice(), &[0; 0x80]].concat();
    assert_eq!(read(&indefinite), None, "indefinite length");
    assert_eq!(read(&[0x04, 0x85, 0, 0, 0, 0, 1, 9]), None, "five length bytes");
    assert_eq!(read(&[0x04, 0x82, 0x01]), None, "fewer length bytes than counted");
    assert_eq!(read(&[0x04]), None, "no length at all");
}
