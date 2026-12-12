use super::*;

fn chapter(millis: u64, title: &str) -> Chapter {
    Chapter {
        at: Duration::from_millis(millis),
        title: title.to_owned(),
    }
}

#[test]
fn the_sidecar_sits_next_to_the_recording() {
    assert_eq!(
        sidecar(Path::new(r"E:\polyrec\game_recording_1.tmp.mp4")),
        Path::new(r"E:\polyrec\game_recording_1.tmp.mp4.markers")
    );
}

#[test]
fn markers_read_back_in_time_order() {
    let dir = tempfile::tempdir().unwrap();
    let recording = dir.path().join("game_recording_1.tmp.mp4");
    append(&recording, &chapter(90_500, "Marker 2")).unwrap();
    append(&recording, &chapter(12_000, "マーカー 1")).unwrap();
    assert_eq!(
        read(&recording),
        [chapter(12_000, "マーカー 1"), chapter(90_500, "Marker 2")]
    );
    remove(&recording);
    assert!(!sidecar(&recording).exists());
    assert!(read(&recording).is_empty(), "no sidecar, no markers");
    remove(&recording);
}

#[test]
fn a_line_cut_off_by_a_crash_is_skipped() {
    assert_eq!(
        parse("1000\tMarker 1\n2000\tMarker 2\n30"),
        [chapter(1000, "Marker 1"), chapter(2000, "Marker 2")]
    );
    assert!(parse("garbage\n\t\nx\ty\n").is_empty());
}

#[test]
fn a_title_with_line_breaks_stays_on_its_line() {
    let dir = tempfile::tempdir().unwrap();
    let recording = dir.path().join("r.tmp.mp4");
    append(&recording, &chapter(5, "two\nlines\tand tab")).unwrap();
    assert_eq!(read(&recording), [chapter(5, "two lines and tab")]);
}

#[test]
fn no_more_than_chpl_can_count() {
    let text: String = (0..300).map(|i| format!("{i}\tM{i}\n")).collect();
    let chapters = parse(&text);
    assert_eq!(chapters.len(), MAX_CHAPTERS);
    assert_eq!(chapters.last().unwrap().at, Duration::from_millis(254));
}

#[test]
fn no_chapters_no_udta() {
    assert_eq!(udta(&[]), None);
}

/// The layout ffmpeg's `mov_read_chpl` reads: version 1, 3 flag bytes, 4
/// reserved, a count, then per chapter a start in 100 ns and a
/// length-prefixed title.
#[test]
fn chpl_is_laid_out_as_ffmpeg_reads_it() {
    let udta = udta(&[chapter(1500, "A"), chapter(61_000, "Bé")]).unwrap();
    let chpl_body: Vec<u8> = [
        &[1u8, 0, 0, 0][..],
        &[0, 0, 0, 0],
        &[2],
        &15_000_000u64.to_be_bytes(),
        &[1],
        b"A",
        &610_000_000u64.to_be_bytes(),
        &[3],
        "Bé".as_bytes(),
    ]
    .concat();
    let mut chpl = (8 + chpl_body.len() as u32).to_be_bytes().to_vec();
    chpl.extend_from_slice(b"chpl");
    chpl.extend_from_slice(&chpl_body);
    assert_eq!(chpl.len(), 39);
    let mut want = vec![0, 0, 0, 8 + chpl.len() as u8];
    want.extend_from_slice(b"udta");
    want.extend_from_slice(&chpl);
    assert_eq!(udta, want);
}

#[test]
fn a_long_title_is_cut_at_a_character_end() {
    let title = "あ".repeat(100); // 300 bytes
    let cut = truncated(&title, MAX_TITLE_BYTES);
    assert_eq!(cut.len(), 255);
    assert!(cut.chars().all(|c| c == 'あ'));
    assert_eq!(truncated("short", 255), "short");
}
