use crate::config::Codec;
use crate::encode::mf::MfSession;
use crate::encode::remux::{ALL_STREAMS, discover_stream_layout, for_each_sample};
use crate::encode::{Container, EncoderParams, RecordingWriter};
use crate::types::{AudioSamples, TrackId, VideoFrame};
use std::path::Path;
use std::time::{Duration, Instant};
use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, IMFSourceReader, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MFCreateMediaType,
    MFCreateSourceReaderFromURL, MFMediaType_Video, MFVideoFormat_NV12,
};
use windows::core::HSTRING;

const TRACKS: [(u32, u16); 2] = [(48_000, 2), (48_000, 1)];

pub(crate) fn params() -> EncoderParams {
    params_with(&TRACKS)
}

fn params_with(tracks: &[(u32, u16)]) -> EncoderParams {
    EncoderParams {
        container: Container::FragmentedMp4,
        ..EncoderParams::tiny_test(Codec::H264, tracks)
    }
}

/// `seconds` of 30 fps video and both tracks' audio (10 ms packets, as
/// WASAPI's), in real time if `realtime`.
pub(crate) fn record(writer: &RecordingWriter, seconds: u64, realtime: bool) {
    record_frames(writer, seconds * 30, realtime);
}

/// `frames` frames of 30 fps video and both tracks' audio alongside.
pub(crate) fn record_frames(writer: &RecordingWriter, frames: u64, realtime: bool) {
    record_tracks(writer, &TRACKS, frames, realtime);
}

/// `frames` frames of 30 fps video and audio alongside for `tracks`
/// (rate, channels), the writer's.
fn record_tracks(writer: &RecordingWriter, tracks: &[(u32, u16)], frames: u64, realtime: bool) {
    let started = Instant::now();
    for frame in 0..frames {
        let pts = Duration::from_millis(frame * 1000 / 30);
        writer
            .write_video(VideoFrame {
                pts,
                data: vec![(frame % 255) as u8; 64 * 64 * 4].into(),
            })
            .expect("write_video");
        for packet in 0..3u64 {
            for (track, (rate, channels)) in tracks.iter().enumerate() {
                let samples = AudioSamples {
                    track_id: TrackId::new(track as u32),
                    pts: pts + Duration::from_millis(packet * 10),
                    samples: vec![0.1; (*rate as usize / 100) * usize::from(*channels)],
                    sample_rate: *rate,
                    channels: *channels,
                };
                writer.write_audio(track, samples).expect("write_audio");
            }
        }
        if realtime {
            let due = started + pts + Duration::from_millis(1000 / 30);
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
        }
    }
}

fn open(path: &Path) -> IMFSourceReader {
    unsafe {
        MFCreateSourceReaderFromURL(&HSTRING::from(path), None)
            .unwrap_or_else(|e| panic!("{} doesn't open: {e}", path.display()))
    }
}

/// Per stream, video first: how many samples, over how long.
fn read_back(path: &Path) -> Vec<(usize, Duration)> {
    let _mf = MfSession::start_mta().unwrap();
    unsafe {
        let reader = open(path);
        let layout = discover_stream_layout(&reader).unwrap();
        reader.SetStreamSelection(ALL_STREAMS, true).unwrap();
        let order: Vec<u32> = std::iter::once(layout.video).chain(layout.audio).collect();
        let mut spans = vec![(0usize, i64::MAX, 0i64); order.len()];
        for_each_sample(&reader, order.len(), None, |stream, sample, time| {
            let at = order.iter().position(|&s| s == stream).unwrap();
            let span = &mut spans[at];
            span.0 += 1;
            span.1 = span.1.min(time);
            span.2 = span.2.max(time + sample.GetSampleDuration().unwrap_or(0));
            Ok(())
        })
        .unwrap();
        spans
            .into_iter()
            .map(|(n, first, end)| (n, Duration::from_nanos((end - first).max(0) as u64 * 100)))
            .collect()
    }
}

fn assert_about(span: Duration, expected: Duration, what: &str) {
    let off = span.abs_diff(expected);
    assert!(
        off < Duration::from_millis(100),
        "{what}: {span:?}, not {expected:?}"
    );
}

fn assert_holds_three_seconds_of_everything(spans: &[(usize, Duration)]) {
    assert_eq!(spans.len(), 3, "video and both audio tracks: {spans:?}");
    assert_eq!(spans[0].0, 90, "every frame");
    for (i, (_, span)) in spans.iter().enumerate() {
        assert_about(*span, Duration::from_secs(3), &format!("stream {i}"));
    }
}

#[test]
fn a_fragmented_recording_holds_every_track() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rec.tmp.mp4");
    let writer = RecordingWriter::new(&path, &params()).expect("writer");
    writer.begin_writing().unwrap();
    record(&writer, 3, false);
    writer.finalize().expect("finalize");
    assert_holds_three_seconds_of_everything(&read_back(&path));
    let unfinished = dir.path().join("rec.frag.mp4");
    unfinished_copy(&path, &unfinished);
    assert_holds_three_seconds_of_everything(&read_back(&unfinished));
}

/// The configuration records and length-prefixed samples are right: a
/// decoder takes them, before Stop finished the file and after.
#[test]
fn a_fragmented_recording_decodes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rec.tmp.mp4");
    let writer = RecordingWriter::new(&path, &params()).expect("writer");
    writer.begin_writing().unwrap();
    record(&writer, 3, false);
    writer.finalize().expect("finalize");
    assert_eq!(decoded_frames(&path), 90);
    let unfinished = dir.path().join("rec.frag.mp4");
    unfinished_copy(&path, &unfinished);
    assert_eq!(decoded_frames(&unfinished), 90);
}

/// How many video frames of `path` a decoder makes.
fn decoded_frames(path: &Path) -> usize {
    let _mf = MfSession::start_mta().unwrap();
    unsafe {
        let reader = open(path);
        let layout = discover_stream_layout(&reader).unwrap();
        reader.SetStreamSelection(ALL_STREAMS, false).unwrap();
        reader.SetStreamSelection(layout.video, true).unwrap();
        let decoded: IMFMediaType = MFCreateMediaType().unwrap();
        decoded
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .unwrap();
        decoded
            .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
            .unwrap();
        reader
            .SetCurrentMediaType(layout.video, None, &decoded)
            .expect("a decoder for it");
        let mut frames = 0;
        for_each_sample(&reader, 1, None, |_, _, _| {
            frames += 1;
            Ok(())
        })
        .expect("decoding");
        frames
    }
}

#[test]
fn a_fragmented_recording_remuxes_to_a_plain_mp4() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rec.frag.mp4");
    record_fragmented(&path);
    let plain = dir.path().join("rec.mp4");
    crate::encode::remux::remux(&path, &plain, &[0, 1]).expect("remux");
    assert_holds_three_seconds_of_everything(&read_back(&plain));
}

/// The top-level boxes of `path`: a plain MP4 has no `moof`.
pub(crate) fn top_level(path: &Path) -> Vec<String> {
    let data = std::fs::read(path).unwrap();
    super::boxes::tests::kinds(&super::boxes::tests::boxes(&data))
        .into_iter()
        .filter(|k| k != "free")
        .collect()
}

fn fragmented_recording(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("app_recording_1.tmp.mp4");
    record_fragmented(&path);
    path
}

/// 3 s of recording at `path`, video and two audio tracks, as it is
/// while being recorded: fragmented, never finished (a recording cut
/// off).
pub(crate) fn record_fragmented(path: &Path) {
    let elsewhere = tempfile::tempdir().unwrap();
    let finished = elsewhere.path().join("rec.mp4");
    record_finished(&finished, 90);
    unfinished_copy(&finished, path);
}

/// `frames` frames of recording at `path`, video and two audio tracks,
/// finished at Stop.
pub(crate) fn record_finished(path: &Path, frames: u64) {
    let writer = RecordingWriter::new(path, &params()).expect("writer");
    writer.begin_writing().unwrap();
    record_frames(&writer, frames, false);
    writer.finalize().expect("finalize");
}

/// The recording `finished` at `to` as it was before Stop finished it:
/// everything before its `moov`, with the placeholder back where its
/// `mdat` header is.
pub(crate) fn unfinished_copy(finished: &Path, to: &Path) {
    std::fs::write(to, unfinished_bytes(finished)).unwrap();
}

/// The recording `finished` at `to` as a finish cut off after its
/// `moov` was written, before its header went in, left it.
pub(crate) fn cut_off_after_index_copy(finished: &Path, to: &Path) {
    let bytes = std::fs::read(finished).unwrap();
    let moov = super::boxes::tests::find(&super::boxes::tests::boxes(&bytes), "moov").at;
    let mut cut_off = unfinished_bytes(finished);
    cut_off.extend_from_slice(&bytes[moov..]);
    std::fs::write(to, cut_off).unwrap();
}

/// The recording `finished` at `to` as it would have been written
/// before recordings were finished in place: no placeholder. (Its
/// fragments' offsets count from their own `moof`, so they still hold.)
pub(crate) fn legacy_copy(finished: &Path, to: &Path) {
    let mut bytes = unfinished_bytes(finished);
    let at = placeholder_at(&bytes);
    bytes.drain(at..at + 16);
    std::fs::write(to, bytes).unwrap();
}

fn unfinished_bytes(finished: &Path) -> Vec<u8> {
    let mut bytes = std::fs::read(finished).unwrap();
    let top = super::boxes::tests::boxes(&bytes);
    let kinds = super::boxes::tests::kinds(&top);
    assert_eq!(kinds, ["ftyp", "mdat", "moov"], "a finished recording");
    let (mdat, moov) = (top[1].at, top[2].at);
    bytes.truncate(moov);
    bytes[mdat..mdat + 16].copy_from_slice(&super::boxes::PLACEHOLDER);
    bytes
}

fn placeholder_at(bytes: &[u8]) -> usize {
    let top = super::boxes::tests::boxes(bytes);
    let free = super::boxes::tests::find(&top, "free").at;
    assert_eq!(bytes[free..free + 16], super::boxes::PLACEHOLDER);
    free
}

/// One sample as Media Foundation reads it back.
#[derive(Clone, PartialEq)]
struct MfSample {
    /// 100 ns units.
    time: i64,
    duration: i64,
    keyframe: bool,
    data: Vec<u8>,
}

impl std::fmt::Debug for MfSample {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use std::hash::{DefaultHasher, Hasher};
        let mut hasher = DefaultHasher::new();
        hasher.write(&self.data);
        write!(
            f,
            "{{ time {}, duration {}, keyframe {}, {} bytes #{:016x} }}",
            self.time,
            self.duration,
            self.keyframe,
            self.data.len(),
            hasher.finish()
        )
    }
}

/// Every sample of `path` as Media Foundation reads it -- what Windows
/// Media Player plays -- per stream, video first.
fn mf_samples(path: &Path) -> Vec<Vec<MfSample>> {
    use windows::Win32::Media::MediaFoundation::MFSampleExtension_CleanPoint;
    let _mf = MfSession::start_mta().unwrap();
    unsafe {
        let reader = open(path);
        let layout = discover_stream_layout(&reader).unwrap();
        reader.SetStreamSelection(ALL_STREAMS, true).unwrap();
        let order: Vec<u32> = std::iter::once(layout.video).chain(layout.audio).collect();
        let mut streams = vec![Vec::new(); order.len()];
        for_each_sample(&reader, order.len(), None, |stream, sample, time| {
            let buffer = sample.ConvertToContiguousBuffer().unwrap();
            let mut data = std::ptr::null_mut();
            let mut len = 0u32;
            buffer.Lock(&mut data, None, Some(&mut len)).unwrap();
            let bytes = if len == 0 {
                &[][..]
            } else {
                std::slice::from_raw_parts(data, len as usize)
            };
            let read = MfSample {
                time,
                duration: sample.GetSampleDuration().unwrap_or(0),
                keyframe: sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0,
                data: bytes.to_vec(),
            };
            buffer.Unlock().unwrap();
            let at = order.iter().position(|&s| s == stream).unwrap();
            streams[at].push(read);
            Ok(())
        })
        .unwrap();
        streams
    }
}

/// How far apart (100 ns units) Media Foundation may read the same
/// sample's time in a fragmented file and in the file finished from it:
/// one tick of audio (23 us at 44.1 kHz). Its reader of fragmented files
/// puts the samples of some fragments a tick early -- the file's own
/// times (each fragment's `tfdt`, and the durations) say otherwise, and
/// it doesn't add up (checked over 20 s) -- and it rounds a plain MP4's
/// times to 100 ns its own way.
const A_TICK: i64 = 250;

/// `mf_samples` of a fragmented recording, its audio streams in the order
/// Media Foundation reads them from the finished file: reversed (see
/// `soft_remux::complete_moov`).
fn as_finished(mut streams: Vec<Vec<MfSample>>) -> Vec<Vec<MfSample>> {
    streams[1..].reverse();
    streams
}

/// `ours` (a finished recording, read by `mf_samples`) against
/// `theirs`: the same samples, at times and for durations within
/// `tolerance` (100 ns units), with the same bytes and keyframes.
///
/// A duration may differ where ours runs exactly to the next sample:
/// where a fragment's audio didn't end where the next fragment's
/// starts, the finished file lengthens (or shortens) its last sample to
/// meet it, keeping every sample's time; Media Foundation reading the
/// fragmented file gives that sample its own length, and leaves the gap.
///
/// And a video sample of `theirs` may be `ours` with the parameter sets
/// put in front of it, marked a keyframe, in two cases:
/// - Media Foundation's MP4 writer -- the remux -- puts an HEVC
///   keyframe's parameter sets in the keyframe itself. The finished
///   file keeps them where the encoder's output had them, and where
///   `hvc1` says they go: in the track's sample description.
/// - A fragment cut at 2 s where the encoder put no keyframe starts with
///   an ordinary frame (an H.264 slice of NAL type 1), and Media
///   Foundation reads such a frame of a fragmented file as a keyframe,
///   parameter sets in front; its remux wrote it so. It isn't one: a
///   player seeking to it couldn't decode from there. The finished file
///   keeps it as the encoder made it.
///
/// How many of the second kind there were.
fn assert_reads_like(
    ours: &[Vec<MfSample>],
    theirs: &[Vec<MfSample>],
    tolerance: i64,
    what: &str,
) -> usize {
    assert_eq!(ours.len(), theirs.len(), "{what}: streams");
    let mut not_keyframes = 0;
    for (stream, (ours, theirs)) in ours.iter().zip(theirs).enumerate() {
        assert_eq!(ours.len(), theirs.len(), "{what}: stream {stream}: samples");
        for (i, (a, b)) in ours.iter().zip(theirs).enumerate() {
            let at = format!("{what}: stream {stream} sample {i}: {a:?} vs {b:?}");
            assert!((a.time - b.time).abs() <= tolerance, "{at}");
            let runs_to_next = ours
                .get(i + 1)
                .is_some_and(|next| (a.time + a.duration - next.time).abs() <= tolerance);
            assert!(
                (a.duration - b.duration).abs() <= tolerance || runs_to_next,
                "{at}"
            );
            if a.keyframe == b.keyframe && a.data == b.data {
                continue;
            }
            let parameter_sets_in_front = stream == 0
                && b.keyframe
                && b.data.len() > a.data.len()
                && b.data.ends_with(&a.data);
            assert!(parameter_sets_in_front, "{at}: different");
            if !a.keyframe {
                not_keyframes += 1;
            }
        }
    }
    not_keyframes
}

/// Per `trak` of `path`'s `moov`, in order: its track_ID, sample entry
/// type, and channel count (audio).
fn top_level_tracks(path: &Path) -> Vec<(u32, String, u16)> {
    use super::boxes::tests::{be32, boxes, children, find, whole};
    let bytes = std::fs::read(path).unwrap();
    let top = boxes(&bytes);
    let moov = find(&top, "moov");
    children(moov, 0)
        .iter()
        .filter(|b| b.kind == "trak")
        .map(|trak| {
            let parts = children(trak, 0);
            let tkhd = whole(&bytes, find(&parts, "tkhd"));
            let id = be32(tkhd, if tkhd[8] == 0 { 20 } else { 28 });
            let mdia = children(find(&parts, "mdia"), 0);
            let minf = children(find(&mdia, "minf"), 0);
            let stbl = children(find(&minf, "stbl"), 0);
            let entry = &children(find(&stbl, "stsd"), 8)[0];
            let channels = if entry.kind == "mp4a" {
                u16::from_be_bytes(entry.body[16..18].try_into().unwrap())
            } else {
                0
            };
            (id, entry.kind.clone(), channels)
        })
        .collect()
}

#[test]
fn a_recording_is_finished_in_place_at_stop() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rec.tmp.mp4");
    record_finished(&path, 90);
    let bytes = std::fs::read(&path).unwrap();
    let top = super::boxes::tests::boxes(&bytes);
    assert_eq!(super::boxes::tests::kinds(&top), ["ftyp", "mdat", "moov"]);
    assert_eq!(
        bytes[top[1].at..top[1].at + 8],
        [0, 0, 0, 1, b'm', b'd', b'a', b't'],
        "the 64-bit mdat header, over the placeholder"
    );
}

/// What Windows Media Player plays of a finished recording is exactly
/// what it played of the recording before it was finished -- however
/// short: one frame, half a second (less than a fragment), 3 seconds.
#[test]
fn a_finished_recording_reads_back_exactly_like_its_fragmented_original() {
    let dir = tempfile::tempdir().unwrap();
    for frames in [1, 15, 90] {
        let finished = dir.path().join(format!("rec{frames}.mp4"));
        record_finished(&finished, frames);
        let original = dir.path().join(format!("rec{frames}.frag.mp4"));
        unfinished_copy(&finished, &original);
        let read = mf_samples(&finished);
        assert_eq!(
            read.len(),
            3,
            "{frames} frames: video and two audio streams"
        );
        assert_eq!(read[0].len(), frames as usize, "every frame");
        let before = as_finished(mf_samples(&original));
        assert_reads_like(&read, &before, A_TICK, &format!("{frames} frames"));
    }
}

/// Every frame of a recording lasts exactly as long as the next, at any
/// fps: its video counts time in thousandths of a frame, as Media
/// Foundation's remux did. It counted in 90 kHz ticks, which 30, 60,
/// 120, 144 and 240 fps divide but other rates may not: at 59 fps,
/// frames took turns lasting 1525 and 1526 ticks, and editors took the
/// video for a variable-rate one.
#[test]
fn every_frame_lasts_the_same_whatever_the_fps() {
    const FPS: u32 = 59;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rec.mp4");
    let writer = RecordingWriter::new(
        &path,
        &EncoderParams {
            fps: FPS,
            ..params_with(&[])
        },
    )
    .expect("writer");
    writer.begin_writing().unwrap();
    let frames = 2 * u64::from(FPS);
    for frame in 0..frames {
        writer
            .write_video(VideoFrame {
                pts: Duration::from_secs(frame) / FPS,
                data: vec![(frame % 255) as u8; 64 * 64 * 4].into(),
            })
            .expect("write_video");
    }
    writer.finalize().expect("finalize");

    let data = std::fs::read(&path).unwrap();
    let moov = super::soft_remux::tests::moov_in(&data);
    let mdhd = super::soft_remux::tests::header(moov, "mdhd", 0);
    assert_eq!(mdhd[8], 0, "a version-0 mdhd");
    assert_eq!(
        super::boxes::tests::be32(&mdhd, 20),
        1000 * FPS,
        "thousandths of a frame"
    );
    let video = super::soft_remux::tests::stbl(moov, 0);
    let stts = super::soft_remux::tests::table(&video, "stts");
    assert_eq!(
        super::boxes::tests::entries(stts, 2),
        [vec![frames as u32, 1000]],
        "every frame as long"
    );
}

/// Against what Stop made before: Media Foundation's own remux. Its MP4
/// sink rescales video to a timescale of its own (from the frame
/// rate), so times may round differently -- by well under 1 ms. (And
/// see `assert_reads_like` for the frames it marked keyframes.)
#[test]
fn a_finished_recording_matches_todays_remux() {
    // Three audio tracks, each its own kind, so their order shows.
    const THREE: [(u32, u16); 3] = [(48_000, 2), (48_000, 1), (44_100, 2)];
    let dir = tempfile::tempdir().unwrap();
    let finished = dir.path().join("rec.mp4");
    let writer = RecordingWriter::new(&finished, &params_with(&THREE)).expect("writer");
    writer.begin_writing().unwrap();
    record_tracks(&writer, &THREE, 90, false);
    writer.finalize().expect("finalize");
    let original = dir.path().join("rec.frag.mp4");
    unfinished_copy(&finished, &original);
    let remuxed = dir.path().join("rec.remuxed.mp4");
    crate::encode::remux::remux(&original, &remuxed, &[0, 1, 2]).expect("remux");
    assert_eq!(
        top_level_tracks(&finished),
        top_level_tracks(&remuxed),
        "the tracks in the same order, numbered the same"
    );

    let marked = assert_reads_like(
        &mf_samples(&finished),
        &mf_samples(&remuxed),
        10_000,
        "against the remux",
    );
    println!("frames the remux marked keyframes that aren't: {marked}");
}

/// An audio track starting after the video, and one missing a stretch:
/// their times come back as recorded.
#[test]
fn a_late_start_and_a_gap_read_back_like_the_original() {
    let dir = tempfile::tempdir().unwrap();
    let finished = dir.path().join("rec.mp4");
    let writer = RecordingWriter::new(&finished, &params()).expect("writer");
    writer.begin_writing().unwrap();
    for frame in 0..90u64 {
        let pts = Duration::from_millis(frame * 1000 / 30);
        writer
            .write_video(VideoFrame {
                pts,
                data: vec![(frame % 255) as u8; 64 * 64 * 4].into(),
            })
            .unwrap();
        for packet in 0..3u64 {
            let at = pts + Duration::from_millis(packet * 10);
            for (track, (rate, channels)) in TRACKS.iter().enumerate() {
                let late = track == 0 && at < Duration::from_millis(30);
                let gap = track == 1
                    && (Duration::from_millis(1000)..Duration::from_millis(1200)).contains(&at);
                if late || gap {
                    continue;
                }
                let samples = AudioSamples {
                    track_id: TrackId::new(track as u32),
                    pts: at,
                    samples: vec![0.1; (*rate as usize / 100) * usize::from(*channels)],
                    sample_rate: *rate,
                    channels: *channels,
                };
                writer.write_audio(track, samples).unwrap();
            }
        }
    }
    writer.finalize().expect("finalize");
    let original = dir.path().join("rec.frag.mp4");
    unfinished_copy(&finished, &original);

    let before = mf_samples(&original);
    // (Media Foundation's stream order isn't the tracks'.)
    assert!(
        before[1..].iter().any(|stream| stream[0].time > 0),
        "a track starts late: {:?}",
        before.iter().map(|s| s[0].time).collect::<Vec<_>>()
    );
    let ours = mf_samples(&finished);
    assert_reads_like(&ours, &as_finished(before), A_TICK, "late start and gap");
}

/// Finishing a short recording in place takes no longer than the remux
/// it replaces, or too little to notice -- a few milliseconds either way
/// at half a second, where it's mostly its two flushes to disk (so a
/// power cut can't leave a broken file), which the remux never did --
/// and adds only the index to the file.
#[test]
fn a_short_recording_grows_only_by_its_index_and_finishes_faster_than_a_remux() {
    let dir = tempfile::tempdir().unwrap();
    let finished = dir.path().join("rec.mp4");
    record_finished(&finished, 15);
    let bytes = std::fs::read(&finished).unwrap();
    let top = super::boxes::tests::boxes(&bytes);
    let moov = bytes.len() - top[2].at;
    let unfinished = dir.path().join("a.tmp.mp4");
    unfinished_copy(&finished, &unfinished);
    let fragmented = std::fs::metadata(&unfinished).unwrap().len() as usize;
    assert_eq!(bytes.len(), fragmented + moov, "it grows by its index only");

    // The median of 5 of each: one alone is mostly scheduling noise at
    // this size (tests run side by side).
    let median = |mut times: Vec<Duration>| {
        times.sort();
        times[times.len() / 2]
    };
    let mut in_place = Vec::new();
    let mut remux = Vec::new();
    let mut remuxed_size = 0;
    for round in 0..5 {
        let copy = dir.path().join(format!("a{round}.tmp.mp4"));
        unfinished_copy(&finished, &copy);
        let started = Instant::now();
        let outcome = super::soft_remux::finish_in_place(&copy);
        in_place.push(started.elapsed());
        assert_eq!(outcome, super::soft_remux::InPlace::Finished);

        // Not `b.tmp.mp4`: the remux writes that while making `b.mp4`.
        let for_remux = dir.path().join(format!("b{round}.frag.mp4"));
        unfinished_copy(&finished, &for_remux);
        let remuxed = dir.path().join(format!("b{round}.mp4"));
        let started = Instant::now();
        crate::encode::remux::remux(&for_remux, &remuxed, &[0, 1]).expect("remux");
        remux.push(started.elapsed());
        remuxed_size = std::fs::metadata(&remuxed).unwrap().len();
    }
    let (in_place, remux) = (median(in_place), median(remux));
    println!(
        "half a second: in place {in_place:?}, remux {remux:?} (medians of 5); {} bytes in place ({fragmented} fragmented + {moov} index), {remuxed_size} remuxed",
        bytes.len()
    );
    // No slower than the remux -- or else too quick to notice: on a slow
    // virtual disk (CI's) the two flushes alone took 106 ms once, where
    // the remux, which flushes nothing, took 11 ms.
    assert!(
        in_place <= remux.max(Duration::from_millis(500)),
        "in place {in_place:?}, remux {remux:?}"
    );
}

/// A track that never got a sample -- the user stopped before an app's
/// audio first came (see the writer's test of it) -- keeps an empty
/// `trak`, and a short recording like that reads, decodes and exports.
/// Media Foundation leaves the empty track out (2 audio streams, so
/// Export offers 2); players reading the file's tracks see all 3. Before,
/// such a recording was worse off: Media Foundation won't open the
/// fragmented file at all ("byte stream type ... unsupported"), so the
/// remux failed and it was kept fragmented, unplayable in Windows Media
/// Player. (In a thread: a stream that never ended would hang reading.)
#[test]
fn a_recording_with_a_track_that_never_got_a_sample_reads() {
    const THREE: [(u32, u16); 3] = [(48_000, 2); 3];
    let (done, result) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rec.mp4");
        let writer = RecordingWriter::new(&path, &params_with(&THREE)).expect("writer");
        writer.begin_writing().unwrap();
        // Tracks 0 and 1 get audio; track 2 none.
        record_tracks(&writer, &THREE[..2], 15, false);
        writer.finalize().expect("finalize");

        assert_eq!(
            top_level(&path),
            ["ftyp", "mdat", "moov"],
            "finished in place"
        );
        assert_eq!(top_level_tracks(&path).len(), 4, "every track in the file");
        assert_eq!(crate::encode::remux::count_audio_tracks(&path).unwrap(), 2);
        let read = mf_samples(&path);
        assert_eq!(read.len(), 3, "video and the two audio streams with sound");
        assert_eq!(read[0].len(), 15, "every frame");
        assert!(read[1..].iter().all(|stream| !stream.is_empty()));
        assert_eq!(decoded_frames(&path), 15);
        let exported = dir.path().join("export.mp4");
        crate::encode::remux::remux(&path, &exported, &[1]).expect("export");
        assert_eq!(
            crate::encode::remux::count_audio_tracks(&exported).unwrap(),
            1
        );
        let _ = done.send(());
    });
    result
        .recv_timeout(Duration::from_secs(60))
        .expect("reading it hung or failed");
}

/// Recovery finds the index by walking the file; Stop has it from the
/// muxer. The same file either way.
#[test]
fn the_sink_and_recovery_finish_a_recording_the_same_way() {
    let dir = tempfile::tempdir().unwrap();
    let finished = dir.path().join("rec.mp4");
    record_finished(&finished, 90);
    let unfinished = dir.path().join("rec.tmp.mp4");
    unfinished_copy(&finished, &unfinished);
    assert_eq!(
        super::soft_remux::finish_in_place(&unfinished),
        super::soft_remux::InPlace::Finished
    );
    assert_eq!(
        std::fs::read(&unfinished).unwrap(),
        std::fs::read(&finished).unwrap()
    );
}

#[test]
fn the_placeholder_doesnt_stop_media_foundation_reading_a_fragmented_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app_recording_1.tmp.mp4");
    record_fragmented(&path);
    assert_eq!(placeholder_at(&std::fs::read(&path).unwrap()), 32);
    assert_eq!(
        crate::encode::remux::count_audio_tracks(&path).unwrap(),
        TRACKS.len()
    );
    assert_holds_three_seconds_of_everything(&read_back(&path));
}

/// Export (a remux with the tracks chosen) takes a finished recording.
#[test]
fn export_reads_a_finished_recording() {
    let dir = tempfile::tempdir().unwrap();
    let finished = dir.path().join("rec.mp4");
    record_finished(&finished, 90);
    let exported = dir.path().join("export.mp4");
    crate::encode::remux::remux(&finished, &exported, &[1]).expect("export");
    assert_eq!(
        crate::encode::remux::count_audio_tracks(&exported).unwrap(),
        1
    );
    assert_eq!(read_back(&exported)[0].0, 90, "every frame");
}

/// Reserves `path` as a recording's name is: with an empty file.
fn reserve(path: &Path) -> Result<std::path::PathBuf, crate::error::AppError> {
    std::fs::write(path, b"").unwrap();
    Ok(path.to_path_buf())
}

/// A recording cut off (fragmented) is finished and moved to its name.
#[test]
fn a_finished_recording_is_a_plain_mp4() {
    let dir = tempfile::tempdir().unwrap();
    let fragmented = fragmented_recording(dir.path());
    assert!(top_level(&fragmented).contains(&"moof".to_owned()));
    let dest = dir.path().join("app_2026.mp4");

    let saved = super::finish(&fragmented, || reserve(&dest)).expect("finish");
    assert_eq!(saved, dest);
    assert!(!fragmented.exists(), "the fragmented one is gone");
    assert!(
        !top_level(&dest).contains(&"moof".to_owned()),
        "{:?}",
        top_level(&dest)
    );
    assert_holds_three_seconds_of_everything(&read_back(&dest));
}

/// The name is reserved only once the file is finished: a finish cut
/// off leaves no empty file holding it.
#[test]
fn the_name_is_reserved_only_once_the_file_is_finished() {
    let dir = tempfile::tempdir().unwrap();
    let fragmented = fragmented_recording(dir.path());
    let dest = dir.path().join("app_2026.mp4");
    super::finish(&fragmented, || {
        let bytes = std::fs::read(&fragmented).unwrap();
        let top = super::boxes::tests::boxes(&bytes);
        assert_eq!(super::boxes::tests::kinds(&top), ["ftyp", "mdat", "moov"]);
        reserve(&dest)
    })
    .expect("finish");
    assert!(dest.exists());
}

/// A recording written before they were finished in place -- no
/// placeholder -- isn't finished any more, and isn't touched: no name
/// is taken for it, and it stays where it was, as it was.
#[test]
fn a_recording_from_before_in_place_finishing_is_left_as_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let finished = dir.path().join("rec.mp4");
    record_finished(&finished, 90);
    let legacy = dir.path().join("app_recording_1.tmp.mp4");
    legacy_copy(&finished, &legacy);
    let before = std::fs::read(&legacy).unwrap();

    let saved = super::finish(&legacy, || panic!("a name was reserved"));
    assert!(saved.is_err());
    assert!(std::fs::read(&legacy).unwrap() == before);
}

/// The file can't be written to (here: read-only), so it can't be
/// finished in place: it's moved to its name as it is, fragmented,
/// which reads all the same.
#[test]
fn a_recording_that_cant_be_finished_in_place_is_kept_fragmented() {
    let dir = tempfile::tempdir().unwrap();
    let fragmented = fragmented_recording(dir.path());
    set_read_only(&fragmented, true);
    let dest = dir.path().join("app_2026.mp4");

    let saved = super::finish(&fragmented, || reserve(&dest));
    set_read_only(&dest, false);
    set_read_only(&fragmented, false);
    saved.expect("finish");
    assert!(!fragmented.exists());
    assert!(top_level(&dest).contains(&"moof".to_owned()));
    assert_holds_three_seconds_of_everything(&read_back(&dest));
}

fn set_read_only(path: &Path, read_only: bool) {
    if let Ok(meta) = std::fs::metadata(path) {
        let mut permissions = meta.permissions();
        permissions.set_readonly(read_only);
        std::fs::set_permissions(path, permissions).unwrap();
    }
}

/// Nothing else -- another copy of PolyRec, say -- can delete or write
/// to a recording while it's being written; reading it is fine.
#[test]
fn a_recording_being_written_is_held_for_writing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app_recording_1.tmp.mp4");
    let writer = RecordingWriter::new(&path, &params()).expect("writer");
    writer.begin_writing().unwrap();
    record(&writer, 2, false);

    let deleted = std::fs::remove_file(&path);
    let written = std::fs::OpenOptions::new().append(true).open(&path);
    let read = std::fs::File::open(&path);
    writer.finalize().expect("finalize");
    assert!(deleted.is_err(), "deleted while being written");
    assert!(written.is_err(), "opened for writing twice");
    assert!(read.is_ok(), "can't be read: {read:?}");
}

/// HEVC from a hardware encoder at 1080p -- what most recordings are,
/// and what Media Foundation's own fragmented MP4 sink won't take --
/// finished in place at Stop: it reads back like its fragmented original
/// and like the remux that finished recordings before, and decodes. 10 s
/// with three audio tracks, like a real recording. Needs a GPU encoder:
/// ignored.
///
/// With `POLYREC_KEEP_SAMPLE_DIR` set, the finished file is kept there
/// (`polyrec-soft-remux-sample-hevc.mp4`) to open in players: a slowly
/// scrolling gradient, silent.
#[test]
#[ignore = "needs a hardware HEVC encoder"]
fn hardware_hevc_through_the_own_sink() {
    const THREE: [(u32, u16); 3] = [(48_000, 2); 3];
    const FRAMES: u64 = 300;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hevc.tmp.mp4");
    let params = EncoderParams {
        width: 1920,
        height: 1080,
        codec: Codec::H265,
        bitrate_bps: 20_000_000,
        allow_hardware_encode: true,
        ..params_with(&THREE)
    };
    let writer = RecordingWriter::new(&path, &params).expect("writer");
    writer.begin_writing().unwrap();
    let started = Instant::now();
    // Two widths of a gradient (BGRA), so a frame's row is a window on
    // it, 8 pixels further each frame.
    let gradient: Vec<u8> = (0..1920 * 2u32)
        .flat_map(|x| {
            let v = (x % 1920 * 255 / 1919) as u8;
            [v, 128, 255 - v, 255]
        })
        .collect();
    for frame in 0..FRAMES {
        let pts = Duration::from_millis(frame * 1000 / 30);
        let shift = (frame as usize * 8 % 1920) * 4;
        let data = gradient[shift..shift + 1920 * 4].repeat(1080);
        writer
            .write_video(VideoFrame {
                pts,
                data: data.into(),
            })
            .unwrap();
        for packet in 0..3u64 {
            for (track, (rate, channels)) in THREE.iter().enumerate() {
                let samples = AudioSamples {
                    track_id: TrackId::new(track as u32),
                    pts: pts + Duration::from_millis(packet * 10),
                    samples: vec![0.0; (*rate as usize / 100) * usize::from(*channels)],
                    sample_rate: *rate,
                    channels: *channels,
                };
                writer.write_audio(track, samples).unwrap();
            }
        }
    }
    writer.finalize().expect("finalize");
    println!("encoded {} s in {:?}", FRAMES / 30, started.elapsed());
    assert_eq!(
        top_level(&path),
        ["ftyp", "mdat", "moov"],
        "finished in place"
    );

    let ours = mf_samples(&path);
    assert_eq!(ours.len(), 4, "video and three audio streams");
    assert_eq!(ours[0].len(), FRAMES as usize, "every frame");
    let original = dir.path().join("hevc.frag.mp4");
    unfinished_copy(&path, &original);
    let before = as_finished(mf_samples(&original));
    assert_reads_like(&ours, &before, A_TICK, "against its fragmented original");
    let remuxed = dir.path().join("hevc.remuxed.mp4");
    crate::encode::remux::remux(&original, &remuxed, &[0, 1, 2]).expect("remux");
    let marked = assert_reads_like(&ours, &mf_samples(&remuxed), 10_000, "against the remux");
    println!("frames the remux marked keyframes that aren't: {marked}");
    assert_eq!(top_level_tracks(&path), top_level_tracks(&remuxed));
    assert_eq!(decoded_frames(&path), FRAMES as usize);

    if let Ok(keep) = std::env::var("POLYREC_KEEP_SAMPLE_DIR") {
        let keep = Path::new(&keep);
        std::fs::create_dir_all(keep).unwrap();
        let sample = keep.join("polyrec-soft-remux-sample-hevc.mp4");
        std::fs::copy(&path, &sample).unwrap();
        println!("kept {}", sample.display());
    }
}

/// The child half of `a_recording_cut_off_reads_back_to_its_last_fragment`:
/// records into the file it's given until it's killed.
#[test]
#[ignore = "run by a_recording_cut_off_reads_back_to_its_last_fragment"]
fn record_until_killed() {
    let Ok(path) = std::env::var("POLYREC_RECORD_UNTIL_KILLED") else {
        return;
    };
    let writer = RecordingWriter::new(Path::new(&path), &params()).expect("writer");
    writer.begin_writing().unwrap();
    record(&writer, 600, true);
}

/// PolyRec killed partway through a recording -- no Finalize, nothing
/// flushed: what was written up to the last fragment reads back. A
/// plain MP4 cut off like this can't be opened at all.
#[test]
fn a_recording_cut_off_reads_back_to_its_last_fragment() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cut_off.tmp.mp4");
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "encode::fmp4::tests::record_until_killed",
        ])
        .env("POLYREC_RECORD_UNTIL_KILLED", &path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    // Long enough for a few one-second fragments, from when the file is
    // made -- a little before the recording itself starts.
    let started = Instant::now();
    while !path.exists() && started.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(3500));
    child.kill().unwrap();
    child.wait().unwrap();

    // Up to the last whole fragment: the one being filled is lost.
    let spans = read_back(&path);
    assert_eq!(spans.len(), 3, "{spans:?}");
    for (i, (_, span)) in spans.iter().enumerate() {
        assert!(
            *span >= Duration::from_millis(1500),
            "stream {i}: only {span:?} of ~3.5 s"
        );
    }
    assert_eq!(
        crate::encode::remux::count_audio_tracks(&path).unwrap(),
        TRACKS.len()
    );

    // Finished at the next start, the same goes.
    assert_eq!(
        super::soft_remux::finish_in_place(&path),
        super::soft_remux::InPlace::Finished
    );
    let spans = read_back(&path);
    assert_eq!(spans.len(), 3, "{spans:?}");
    for (i, (_, span)) in spans.iter().enumerate() {
        assert!(
            *span >= Duration::from_millis(1500),
            "finished: stream {i}: only {span:?} of ~3.5 s"
        );
    }
}

/// The chapters in the finished file at `path`: `(start in 100 ns,
/// title)` from its `moov/udta/chpl`, none without one.
fn chapters_in(path: &Path) -> Vec<(u64, String)> {
    use super::boxes::tests::{be64, boxes, children, find};
    let data = std::fs::read(path).unwrap();
    let top = boxes(&data);
    let moov_children = children(find(&top, "moov"), 0);
    let Some(udta) = moov_children.iter().find(|b| b.kind == "udta") else {
        return Vec::new();
    };
    let inside = children(udta, 0);
    let chpl = find(&inside, "chpl").body;
    assert_eq!(chpl[0], 1, "chpl version 1");
    let mut at = 9;
    (0..chpl[8])
        .map(|_| {
            let start = be64(chpl, at);
            let len = usize::from(chpl[at + 8]);
            let title = String::from_utf8(chpl[at + 9..at + 9 + len].to_vec()).unwrap();
            at += 9 + len;
            (start, title)
        })
        .collect()
}

fn marker(millis: u64, title: &str) -> super::chapters::Chapter {
    super::chapters::Chapter {
        at: Duration::from_millis(millis),
        title: title.to_owned(),
    }
}

/// Markers set while recording are chapters in the file Stop finishes,
/// and the sidecar that held them goes once it's saved.
#[test]
fn markers_become_chapters_at_stop() {
    let dir = tempfile::tempdir().unwrap();
    let temp = dir.path().join("app_recording_1.tmp.mp4");
    let _mf = MfSession::start_mta().unwrap();
    let writer = RecordingWriter::new(&temp, &params()).expect("writer");
    writer.begin_writing().unwrap();
    record_frames(&writer, 90, false);
    // As the dashboard sets them: on the sidecar, before the finish.
    super::chapters::append(&temp, &marker(500, "Marker 1")).unwrap();
    super::chapters::append(&temp, &marker(1_250, "マーカー 2")).unwrap();
    writer.finalize().expect("finalize");

    let dest = dir.path().join("app.mp4");
    let saved = super::finish(&temp, || {
        std::fs::write(&dest, b"").unwrap();
        Ok(dest.clone())
    })
    .expect("finish");
    assert_eq!(
        chapters_in(&saved),
        [
            (5_000_000, "Marker 1".to_owned()),
            (12_500_000, "マーカー 2".to_owned())
        ]
    );
    assert!(!super::chapters::sidecar(&temp).exists(), "sidecar removed");
    assert_holds_three_seconds_of_everything(&read_back(&saved));
}

/// A recording cut off keeps its markers: the finish at the next start
/// reads them from the sidecar.
#[test]
fn markers_survive_a_recording_cut_off() {
    let dir = tempfile::tempdir().unwrap();
    let temp = dir.path().join("app_recording_1.tmp.mp4");
    record_fragmented(&temp);
    super::chapters::append(&temp, &marker(2_000, "Marker 1")).unwrap();
    assert_eq!(
        super::soft_remux::finish_in_place(&temp),
        super::soft_remux::InPlace::Finished
    );
    assert_eq!(chapters_in(&temp), [(20_000_000, "Marker 1".to_owned())]);
}

/// No markers, no `udta`: the file is what it always was.
#[test]
fn no_markers_no_chapters() {
    let dir = tempfile::tempdir().unwrap();
    let temp = dir.path().join("app_recording_1.tmp.mp4");
    record_fragmented(&temp);
    assert_eq!(
        super::soft_remux::finish_in_place(&temp),
        super::soft_remux::InPlace::Finished
    );
    assert!(chapters_in(&temp).is_empty());
}
