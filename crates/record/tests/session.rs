//! Sessions written and read back, across threads and processes.
#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration as StdDuration, Instant};

use base::containers::RobotArray;
use base::ids::{RobotId, TeamColor};
use base::schema::to_bytes;
use base::time::{Duration, Timestamp};
use base::{Record, Vec2};
use record::buffer::Buffer;
use record::item::{Sites, decode};
use record::reader::{Body, Reader, State, StreamId};
use record::recorder::{self, Room};
use record::schema::Value;
use record::sessions;
use record::sink::{Context, install};
use record::store::{ConfigPart, Error, FORMAT_VERSION, SegmentSize, TickRecord, Writer};
use record::{Color, draw, plot};

/// A directory of its own, gone when the test ends.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let unique = format!("tyr-record-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let dir = std::env::temp_dir().join(unique);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const SMALL: SegmentSize = SegmentSize { bytes: 16 << 10, rows: 64 };

fn at(ms: i64) -> Timestamp {
    Timestamp::ZERO + Duration::from_millis(ms)
}

fn create(dir: &Path, size: SegmentSize) -> Writer {
    Writer::create(dir, at(0), at(0), "test build", size).unwrap()
}

fn create_packed(dir: &Path, size: SegmentSize) -> Writer {
    let mut writer = create(dir, size);
    writer.pack(|| {}).unwrap();
    writer
}

const PLAIN_AND_PACKED: [fn(&Path, SegmentSize) -> Writer; 2] = [create, create_packed];

/// The files of a session but its lock.
fn files(dir: &Path) -> Vec<String> {
    let names = fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let mut names: Vec<_> = names.filter(|name| name != "lock").collect();
    names.sort_unstable();
    names
}

fn tick(module: u8, team: Option<TeamColor>, index: u64, start: Timestamp) -> TickRecord {
    TickRecord {
        module,
        team,
        index,
        start,
        end: start + Duration::from_millis(3),
        time: start,
        dt: Duration::from_millis(10),
        packet_arrival: Some(start - Duration::from_millis(2)),
        world: Some(index * 4),
        inputs: index * 3..index * 3 + 3,
        feedback: index..index + 2,
        config_version: 1,
        ..TickRecord::default()
    }
}

fn error<T>(result: Result<T, Error>) -> Error {
    match result {
        Ok(_) => panic!("expected an error"),
        Err(error) => error,
    }
}

#[test]
fn every_kind_reads_back() {
    let temp = TempDir::new();
    let dir = temp.join("a");
    let mut writer = create(&dir, SMALL);
    let mut robots: RobotArray<f32> = RobotArray::new();
    robots.insert(RobotId::from_index(5), 1.5);
    writer.config(ConfigPart::Schema, 1, at(0), b"schema").unwrap();
    writer.config(ConfigPart::Values, 1, at(0), b"a = 1").unwrap();
    writer.input(2, 10, at(1), b"packet").unwrap();
    writer.message(1, Some(TeamColor::Blue), 7, at(2), &robots).unwrap();
    writer.message(1, Some(TeamColor::Blue), 8, at(3), &robots).unwrap();
    writer.config(ConfigPart::Change, 2, at(3), b"a = 2").unwrap();
    let written = TickRecord { panicked: true, ..tick(4, Some(TeamColor::Blue), 9, at(4)) };
    writer.tick(&written, b"debug bytes").unwrap();
    writer.input(2, 11, at(5), b"").unwrap();
    writer.sites(&written, b"no description").unwrap();
    writer.close();

    let mut reader = Reader::open(&dir).unwrap();
    assert_eq!((reader.state(), reader.build()), (State::Closed, "test build"));
    assert_eq!((reader.records(), reader.corrupt()), (11, 0));
    assert_eq!(reader.poll().unwrap(), 0);
    assert_eq!(reader.time_range(), (at(0), at(5)));

    let body = |number| reader.get(number).unwrap().body;
    assert!(matches!(body(0), Body::Session("test build")));
    assert!(matches!(body(1), Body::Config(ConfigPart::Schema, b"schema")));
    assert!(matches!(body(2), Body::Config(ConfigPart::Values, b"a = 1")));
    assert!(matches!(body(3), Body::Input(b"packet")));
    assert!(matches!(body(4), Body::Type(_)), "the type comes before its first message, once");
    assert!(matches!(body(7), Body::Config(ConfigPart::Change, b"a = 2")));
    assert!(matches!(body(9), Body::Input(b"")));
    assert!(matches!(body(10), Body::Sites(b"no description")));

    let entry = reader.get(6).unwrap();
    assert_eq!((entry.time, entry.key, entry.source, entry.team), (at(3), 8, 1, Some(TeamColor::Blue)));
    let Body::Message(message) = entry.body else { panic!() };
    assert_eq!(message.bytes, to_bytes(&robots));
    assert_eq!(message.read::<RobotArray<f32>>().unwrap(), robots);
    assert!(matches!(message.read::<RobotArray<u32>>(), Err(Error::Layout)));
    assert_eq!(message.read::<RobotArray<f32>>().unwrap(), robots, "from the remembered type");
    assert!(reader.type_of::<RobotArray<u32>>().is_none());
    assert_eq!(message.decode().unwrap(), Value::Robots(vec![(5, Value::F32(1.5))]));
    assert_eq!(reader.type_of::<RobotArray<f32>>().unwrap().number, message.ty.number);

    let Body::Tick(read) = body(8) else { panic!() };
    assert_eq!((read.record, read.debug, read.debug_lost), (written, &b"debug bytes"[..], false));
    assert!(matches!(reader.get(11), Err(Error::Corrupt(_))));
}

/// Writes `count` packets of `len(i)` bytes, each filled with its number, 1 ms apart.
fn write_inputs(writer: &mut Writer, range: std::ops::Range<u64>, len: impl Fn(u64) -> usize) {
    for i in range {
        writer.input(0, i, at(i as i64), &vec![i as u8; len(i)]).unwrap();
    }
}

fn check_inputs(reader: &Reader, range: std::ops::Range<u64>, len: impl Fn(u64) -> usize) {
    let numbers = reader.stream(StreamId::input(0));
    for i in range {
        let entry = reader.get(numbers[i as usize]).unwrap();
        let Body::Input(bytes) = entry.body else { panic!() };
        assert_eq!((entry.key, entry.time), (i, at(i as i64)));
        assert!(bytes.len() == len(i) && bytes.iter().all(|byte| *byte == i as u8), "packet {i}");
    }
}

#[test]
fn segments_roll_over_when_bytes_or_rows_run_out() {
    let temp = TempDir::new();
    // The first length fills the 14 kB payload area first, the second the 64 rows.
    for (name, len, segments) in [("bytes", 1000, 36), ("rows", 8, 8)] {
        let dir = temp.join(name);
        let mut writer = create(&dir, SMALL);
        write_inputs(&mut writer, 0..500, |_| len);
        let largest = writer.max_payload();
        assert!(matches!(writer.input(0, 500, at(500), &vec![0; largest + 1]), Err(Error::TooLarge(_))));
        writer.input(1, 0, at(500), &vec![9; largest]).unwrap();
        writer.close();
        let reader = Reader::open(&dir).unwrap();
        assert_eq!((reader.state(), reader.corrupt()), (State::Closed, 0));
        check_inputs(&reader, 0..500, |_| len);
        let Body::Input(bytes) = reader.get(reader.records() - 1).unwrap().body else { panic!() };
        assert_eq!(bytes.len(), largest);
        let files = fs::read_dir(&dir).unwrap().count() - 1;
        assert!((segments..=segments + 3).contains(&files), "{name}: {files} segments");
    }
}

#[test]
fn seek_and_streams_find_records_by_time_and_key() {
    let temp = TempDir::new();
    let dir = temp.join("a");
    let mut writer = create(&dir, SMALL);
    // As in a match: a tick is written after packets that arrived while it ran. One tick
    // index is missing and yellow stops half way.
    let mut times = vec![at(0)];
    for i in 0..1000_u64 {
        let now = at(10 * i as i64);
        writer.input(0, i, now + Duration::from_millis(2), b"packet").unwrap();
        times.push(now + Duration::from_millis(2));
        if i != 500 {
            writer.tick(&tick(1, Some(TeamColor::Blue), i, now), &[1; 100]).unwrap();
            times.push(now);
        }
        if i < 400 {
            writer.tick(&tick(1, Some(TeamColor::Yellow), i, now), &[2; 50]).unwrap();
            times.push(now);
        }
    }
    writer.close();
    let reader = Reader::open(&dir).unwrap();
    assert_eq!(reader.records(), times.len() as u64);
    for ms in (-20..10_020).step_by(7) {
        let expected = times.iter().position(|time| *time >= at(ms)).unwrap_or(times.len());
        assert_eq!(reader.seek(at(ms)), expected as u64, "seek to {ms} ms");
    }

    let blue = StreamId::tick(1, Some(TeamColor::Blue));
    let yellow = StreamId::tick(1, Some(TeamColor::Yellow));
    let index = |number: Option<u64>| number.map(|number| reader.get(number).unwrap().key);
    assert_eq!(index(reader.at(blue, at(-1))), None);
    assert_eq!(index(reader.at(blue, at(0))), Some(0));
    assert_eq!(index(reader.at(blue, at(1239))), Some(123));
    assert_eq!(index(reader.at(yellow, at(9000))), Some(399), "the last one, long ago");
    assert_eq!(index(reader.with_key(blue, 499)), Some(499));
    assert_eq!(index(reader.with_key(blue, 500)), None);
    let from = |key| reader.from_key(blue, key).len();
    assert_eq!([from(0), from(500), from(5000)], [999, 499, 0], "500 itself is not there");
    assert_eq!(index(reader.with_key(blue, 1000)), None);
    assert_eq!(index(reader.with_key(StreamId::tick(2, None), 0)), None);
    let keys: Vec<_> =
        reader.window(blue, at(4970), at(5020)).iter().map(|n| reader.get(*n).unwrap().key).collect();
    assert_eq!(keys, [497, 498, 499, 501, 502]);
    assert!(reader.window(blue, at(5020), at(4970)).is_empty());
    assert_eq!(reader.streams().count(), 4);
}

/// Follows a session until its end and checks every packet on the way.
fn tail(dir: &Path, count: u64, len: impl Fn(u64) -> usize) -> State {
    let deadline = Instant::now() + StdDuration::from_secs(60);
    let mut reader = loop {
        match Reader::open(dir) {
            Ok(reader) => break reader,
            Err(_) => assert!(Instant::now() < deadline, "no session"),
        }
        std::thread::yield_now();
    };
    let mut seen = 0;
    loop {
        reader.poll().unwrap();
        let now = reader.stream(StreamId::input(0)).len() as u64;
        check_inputs(&reader, seen..now, &len);
        seen = now;
        let state = reader.state();
        if state != State::Live {
            assert_eq!((seen, reader.corrupt()), (count, 0));
            return state;
        }
        assert!(Instant::now() < deadline, "saw {seen} of {count}");
        std::thread::yield_now();
    }
}

fn varied(i: u64) -> usize {
    (i * 37 % 900) as usize
}

#[test]
fn a_reader_thread_follows_the_writer() {
    for create in PLAIN_AND_PACKED {
        let temp = TempDir::new();
        let dir = temp.join("a");
        std::thread::scope(|scope| {
            let readers: [_; 2] = std::array::from_fn(|_| scope.spawn(|| tail(&dir, 20_000, varied)));
            let mut writer = create(&dir, SMALL);
            write_inputs(&mut writer, 0..20_000, varied);
            writer.close();
            for reader in readers {
                assert_eq!(reader.join().unwrap(), State::Closed);
            }
        });
        check_inputs(&Reader::open(&dir).unwrap(), 0..20_000, varied);
    }
}

/// Everything the reader says about each record.
fn dump(reader: &Reader) -> Vec<String> {
    let entry = |number| {
        let entry = reader.get(number).unwrap();
        let body = match entry.body {
            Body::Session(build) => build.to_owned(),
            Body::Type(bytes) | Body::Input(bytes) | Body::Sites(bytes) | Body::Config(_, bytes) => {
                format!("{bytes:?}")
            }
            Body::Message(message) => format!("{} {:?}", message.ty.number, message.bytes),
            Body::Tick(tick) => {
                format!("{:?} {:?} {} {}", tick.record, tick.debug, tick.debug_lost, tick.debug_cut)
            }
        };
        format!("{} {} {} {:?} {body}", entry.time, entry.key, entry.source, entry.team)
    };
    (0..reader.records()).map(entry).collect()
}

/// Prevents: a packed session says something else than the plain one, or is no smaller.
#[test]
fn a_packed_session_reads_like_the_plain_one() {
    let temp = TempDir::new();
    // Segments with several blocks, and one record that is larger than a block.
    let size = SegmentSize { bytes: 2 << 20, rows: 4096 };
    let mut noise = base::rng::Rng::new(1);
    let noise: Vec<u8> = (0..300 << 10).map(|_| noise.next_u64() as u8).collect();
    let dirs = [temp.join("plain"), temp.join("packed")];
    for (dir, create) in dirs.iter().zip(PLAIN_AND_PACKED) {
        let mut writer = create(dir, size);
        writer.config(ConfigPart::Values, 1, at(0), b"a = 1").unwrap();
        for i in 0..9000 {
            let time = at(i as i64);
            // Does not pack at all, and is empty at times.
            writer.input(0, i, time, &noise[i as usize..][..varied(i)]).unwrap();
            writer.message(1, None, i, time, &[i; 16]).unwrap();
            writer.tick(&tick(1, None, i, time), &[i as u8; 200]).unwrap();
            if i % 4000 == 0 {
                writer.config(ConfigPart::Values, 2 + i, time, &noise).unwrap();
            }
        }
        assert_eq!(writer.close(), 0);
    }
    let [plain, packed] = dirs.each_ref().map(|dir| Reader::open(dir).unwrap());
    assert_eq!((packed.state(), packed.corrupt()), (State::Closed, 0));
    assert!(dump(&plain) == dump(&packed));
    for ms in (0..9000).step_by(501) {
        let id = StreamId::tick(1, None);
        assert_eq!(plain.seek(at(ms)), packed.seek(at(ms)));
        assert_eq!(plain.window(id, at(ms), at(ms + 9)), packed.window(id, at(ms), at(ms + 9)));
    }

    let count = files(&dirs[0]).len();
    assert!(count > 3);
    assert_eq!(files(&dirs[1]), (0..count).map(|i| format!("{i:06}.pack")).collect::<Vec<_>>());
    let sessions = sessions::list(&temp.0).unwrap();
    let bytes = |dir: &Path| sessions.iter().find(|session| session.path == dir).unwrap().bytes;
    // The noise alone is 4 MB.
    let sizes = dirs.each_ref().map(|dir| bytes(dir));
    assert!(sizes[1] < 5 << 20 && sizes[0] > 10 << 20, "{sizes:?}");
}

/// Prevents: a viewer that is open during a match keeps the disk space of every plain segment.
#[test]
fn a_reader_goes_over_to_the_packed_files() {
    let temp = TempDir::new();
    let dir = temp.join("a");
    let mut writer = create_packed(&dir, SMALL);
    let mut reader = Reader::open(&dir).unwrap();
    for i in 0..500 {
        write_inputs(&mut writer, i..i + 1, varied);
        reader.poll().unwrap();
    }
    // On Windows the plain files go only after the reader has let go of them.
    let mut next = 500;
    wait_for("the plain files to go", || {
        reader.poll().unwrap();
        let files = files(&dir);
        let count = |extension| files.iter().filter(|name| name.ends_with(extension)).count();
        // It tries again with each segment that follows. Not faster than it can pack them, which
        // takes a while where syncing a file is slow.
        if files.last().is_some_and(|last| count(".pack") as u64 >= last[..6].parse().unwrap()) {
            write_inputs(&mut writer, next..next + 16, varied);
            next += 16;
        }
        count(".seg") <= 2
    });
    // What was written after the last one.
    reader.poll().unwrap();
    #[cfg(target_os = "linux")]
    {
        let maps = fs::read_to_string("/proc/self/maps").unwrap();
        let ours = maps.lines().filter(|line| line.contains(dir.to_str().unwrap()) && line.contains(".seg"));
        // The writer's, and in the reader the last ones.
        assert!(ours.clone().count() <= 4, "{:?}", ours.collect::<Vec<_>>());
    }
    check_inputs(&reader, 0..next, varied);
    write_inputs(&mut writer, next..next + 1, varied);
    assert_eq!(writer.close(), 0);
    // The last one has a record that this reader has not taken in, so it cannot go over yet.
    reader.adopt_packed();
    assert_eq!((reader.records(), reader.state()), (next + 1, State::Live));
    assert_eq!(reader.poll().unwrap(), 1);
    assert_eq!(reader.state(), State::Closed);
    check_inputs(&reader, 0..next + 1, varied);
    #[cfg(target_os = "linux")]
    {
        let maps = fs::read_to_string("/proc/self/maps").unwrap();
        let ours = maps.lines().filter(|line| line.contains(dir.to_str().unwrap()) && line.contains(".seg"));
        assert_eq!(ours.count(), 0, "it lets go of the last one too");
    }
}

/// Prevents: the matches that were recorded before segments were packed cannot be opened.
#[test]
fn sessions_of_the_version_before_can_be_read() {
    let temp = TempDir::new();
    let dir = temp.join("a");
    let mut writer = create(&dir, SMALL);
    write_inputs(&mut writer, 0..500, varied);
    writer.close();
    let set_version = |version: u32| {
        for name in files(&dir) {
            let mut bytes = fs::read(dir.join(&name)).unwrap();
            bytes[8..12].copy_from_slice(&version.to_le_bytes());
            fs::write(dir.join(&name), bytes).unwrap();
        }
    };
    set_version(2);
    let reader = Reader::open(&dir).unwrap();
    assert_eq!((reader.state(), reader.corrupt()), (State::Closed, 0));
    check_inputs(&reader, 0..500, varied);
    drop(reader);
    for version in [1, FORMAT_VERSION + 1] {
        set_version(version);
        assert!(matches!(error(Reader::open(&dir)), Error::Version(found) if found == version));
    }
}

/// Prevents: one damaged byte among the first records makes the whole match unreadable.
#[test]
fn a_session_opens_when_its_first_blocks_are_damaged() {
    let temp = TempDir::new();
    let dir = temp.join("a");
    let mut writer = create_packed(&dir, SMALL);
    for i in 0..100 {
        // Packs well: a block that does not is stored as it is, and cannot be seen to be damaged.
        writer.input(0, i, at(i as i64), &[1; 400]).unwrap();
    }
    assert_eq!(writer.close(), 0);
    let path = dir.join("000000.pack");
    let mut bytes = fs::read(&path).unwrap();
    let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    let (rows, blocks) = (word(28), word(60));
    assert_eq!(blocks, 2, "the session record, and the rest of a small segment");
    let second = word(64 + rows * 32 + 16 + 8);
    bytes[second..].fill(0xff);
    fs::write(&path, bytes).unwrap();
    let reader = Reader::open(&dir).unwrap();
    assert_eq!(reader.build(), "test build");
    assert!(reader.get(1).is_err());
    assert!(reader.get(rows as u64).is_ok(), "the next segment");
}

/// Prevents: a power cut or a crash while packing loses the segment, or leaves files for good.
#[test]
fn what_a_packer_left_that_died_does_no_harm() {
    let temp = TempDir::new();
    let [plain, packed] = [temp.join("plain"), temp.join("packed")];
    for (dir, create) in [&plain, &packed].into_iter().zip(PLAIN_AND_PACKED) {
        let mut writer = create(dir, SMALL);
        write_inputs(&mut writer, 0..500, varied);
        writer.close();
    }
    // It died before it had deleted a plain file, and while it wrote the next packed one.
    fs::copy(packed.join("000000.pack"), plain.join("000000.pack")).unwrap();
    let half = fs::read(packed.join("000001.pack")).unwrap();
    fs::write(plain.join("000001.tmp"), &half[..half.len() / 2]).unwrap();
    fs::write(plain.join("notes.txt"), b"not ours").unwrap();
    let mut expected = files(&plain);
    let reader = Reader::open(&plain).unwrap();
    assert_eq!((reader.state(), reader.corrupt()), (State::Closed, 0));
    check_inputs(&reader, 0..500, varied);
    drop(reader);

    // A writer may still be at it.
    let lock = fs::File::open(plain.join("lock")).unwrap();
    lock.lock().unwrap();
    sessions::prune(&temp.0, 10, u64::MAX).unwrap();
    assert_eq!(files(&plain), expected);
    drop(lock);
    wait_for("the lock to be free", || !sessions::list(&temp.0).unwrap().iter().any(|it| it.live));
    sessions::prune(&temp.0, 10, u64::MAX).unwrap();
    expected.retain(|name| !["000000.seg", "000001.tmp"].contains(&name.as_str()));
    assert_eq!(files(&plain), expected);
    check_inputs(&Reader::open(&plain).unwrap(), 0..500, varied);
}

/// Prevents: a segment that could not be packed is lost, or nobody hears of it.
#[test]
fn a_segment_that_cannot_be_packed_stays_plain() {
    let temp = TempDir::new();
    let dir = temp.join("a");
    let mut writer = create_packed(&dir, SMALL);
    // In the way of the file it writes first.
    fs::create_dir(dir.join("000001.tmp")).unwrap();
    write_inputs(&mut writer, 0..500, varied);
    assert_eq!(writer.close(), 1);
    let plain: Vec<_> = files(&dir).into_iter().filter(|name| name.ends_with(".seg")).collect();
    assert_eq!(plain, ["000001.seg"]);
    let reader = Reader::open(&dir).unwrap();
    assert_eq!((reader.state(), reader.corrupt()), (State::Closed, 0));
    check_inputs(&reader, 0..500, varied);
}

const CHILD_DIR: &str = "TYR_RECORD_TEST_CHILD_DIR";
const CHILD_PACKS: &str = "TYR_RECORD_TEST_CHILD_PACKS";
const CHILD_PACKETS: u64 = 20_000;

/// Not a test of its own: the process that `a_reader_survives_a_writer_that_dies` starts.
#[test]
fn child_writer() {
    let Some(dir) = std::env::var_os(CHILD_DIR) else { return };
    let packs = std::env::var_os(CHILD_PACKS).is_some();
    let mut writer = PLAIN_AND_PACKED[usize::from(packs)](Path::new(&dir), SMALL);
    write_inputs(&mut writer, 0..CHILD_PACKETS, varied);
    std::process::abort();
}

#[test]
fn a_reader_survives_a_writer_that_dies() {
    for packs in [false, true] {
        let temp = TempDir::new();
        let dir = temp.join("a");
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", "child_writer", "--nocapture"])
            .env(CHILD_DIR, &dir)
            .stderr(std::process::Stdio::null())
            .stdout(std::process::Stdio::null());
        if packs {
            child.env(CHILD_PACKS, "1");
        }
        let mut child = child.spawn().unwrap();
        let state = tail(&dir, CHILD_PACKETS, varied);
        assert!(!child.wait().unwrap().success());
        assert_eq!(state, State::Crashed);
        // Whatever the packer was at, it is all there for the next one too.
        let reader = Reader::open(&dir).unwrap();
        assert_eq!((reader.state(), reader.corrupt()), (State::Crashed, 0));
        check_inputs(&reader, 0..CHILD_PACKETS, varied);
    }
}

#[test]
fn a_session_dropped_without_closing_keeps_its_records() {
    let temp = TempDir::new();
    let dir = temp.join("a");
    let mut writer = create(&dir, SMALL);
    write_inputs(&mut writer, 0..300, |_| 100);
    let mut reader = Reader::open(&dir).unwrap();
    assert_eq!(reader.state(), State::Live);
    write_inputs(&mut writer, 300..301, |_| 100);
    drop(writer);
    assert_eq!(reader.state(), State::Live, "there is a record left to poll");
    assert_eq!(reader.poll().unwrap(), 1);
    wait_for("the lock to be free", || reader.state() == State::Crashed);
    check_inputs(&reader, 0..301, |_| 100);
}

/// A lock can outlive its writer for a moment here: the process that another test of this
/// binary starts has a copy of every open file until it runs its own program.
fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + StdDuration::from_secs(60);
    while !done() {
        assert!(Instant::now() < deadline, "waited for {what}");
        std::thread::yield_now();
    }
}

/// Uses everything a reader offers.
fn exercise(reader: &mut Reader) -> usize {
    let mut errors = reader.poll().is_err() as usize;
    for number in 0..reader.records() + 1 {
        match reader.get(number) {
            Ok(entry) => {
                if let Body::Message(message) = entry.body {
                    errors += message.decode().is_err() as usize;
                    errors += message.read::<RobotArray<f32>>().is_err() as usize;
                }
            }
            Err(_) => errors += 1,
        }
    }
    for ms in [-1, 0, 50, 100, 1_000_000] {
        reader.seek(at(ms));
        for id in reader.streams() {
            reader.at(id, at(ms));
            reader.with_key(id, ms as u64);
            reader.window(id, at(ms), at(ms + 50));
        }
    }
    reader.state();
    errors
}

#[test]
fn damaged_files_give_errors_and_no_panics() {
    damage(create, "seg");
}

#[test]
fn damaged_packed_files_give_errors_and_no_panics() {
    damage(create_packed, "pack");
}

fn damage(create: fn(&Path, SegmentSize) -> Writer, extension: &str) {
    let temp = TempDir::new();
    let dir = temp.join("a");
    let mut writer = create(&dir, SegmentSize { bytes: 4096, rows: 16 });
    let robots: RobotArray<f32> =
        RobotId::all().map(|id| (id, 1.0)).fold(RobotArray::new(), |mut all, (id, value)| {
            all.insert(id, value);
            all
        });
    for i in 0..40 {
        writer.input(0, i, at(i as i64), &[1; 40]).unwrap();
        writer.message(1, None, i, at(i as i64), &robots).unwrap();
        writer.tick(&tick(1, None, i, at(i as i64)), &[3; 64]).unwrap();
    }
    writer.close();
    assert_eq!(exercise(&mut Reader::open(&dir).unwrap()), 1, "only the record past the end");

    let count = fs::read_dir(&dir).unwrap().count() - 1;
    let good: Vec<Vec<u8>> =
        (0..count).map(|i| fs::read(dir.join(format!("{i:06}.{extension}"))).unwrap()).collect();
    let seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut state = seed;
    let mut random = |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % below as u64) as usize
    };
    let (mut refused, mut damaged) = (0, 0);
    for round in 0..1500 {
        // A new directory each time: a mapped file must not change under its reader.
        let copy = temp.join(&format!("copy{round}"));
        fs::create_dir(&copy).unwrap();
        for (index, bytes) in good.iter().enumerate() {
            let mut bytes = bytes.clone();
            if random(3) == 0 {
                for _ in 0..1 + random(4) {
                    // Half of the damage goes to the header and the rows.
                    let range = if random(2) == 0 { 64 + 16 * 32 } else { bytes.len() };
                    bytes[random(range)] ^= 1 << random(8);
                }
            }
            if random(20) == 0 {
                bytes.truncate(random(bytes.len()));
            }
            if random(40) != 0 {
                fs::write(copy.join(format!("{index:06}.{extension}")), bytes).unwrap();
            }
        }
        match Reader::open(&copy) {
            Ok(mut reader) => damaged += (exercise(&mut reader) > 1) as usize,
            Err(_) => refused += 1,
        }
        fs::remove_dir_all(&copy).unwrap();
    }
    assert!(refused > 50 && damaged > 500, "refused {refused}, damaged {damaged}, seed {seed:#x}");
}

#[test]
fn a_missing_segment_or_another_version_is_reported() {
    let temp = TempDir::new();
    let dir = temp.join("a");
    let mut writer = create(&dir, SMALL);
    write_inputs(&mut writer, 0..200, |_| 8);
    writer.close();
    fs::remove_file(dir.join("000002.seg")).unwrap();
    let mut reader = Reader::open(&dir).unwrap();
    assert_eq!((reader.state(), reader.records()), (State::Damaged, 128));
    assert!(matches!(reader.poll(), Err(Error::Io(_))));
    check_inputs(&reader, 0..127, |_| 8);

    let mut first = fs::read(dir.join("000000.seg")).unwrap();
    first[8] = 99;
    let future = temp.join("future");
    fs::create_dir(&future).unwrap();
    fs::write(future.join("000000.seg"), &first).unwrap();
    assert!(matches!(error(Reader::open(&future)), Error::Version(99)));
    let empty = temp.join("empty");
    fs::create_dir(&empty).unwrap();
    assert!(matches!(error(Reader::open(&empty)), Error::Io(_)));
    fs::write(empty.join("000000.seg"), b"").unwrap();
    assert!(matches!(error(Reader::open(&empty)), Error::NotASession));
}

#[test]
fn a_session_never_writes_into_an_existing_directory() {
    let temp = TempDir::new();
    let dir = temp.join("a");
    create(&dir, SMALL).close();
    assert!(matches!(error(Writer::create(&dir, at(0), at(0), "", SMALL)), Error::Io(_)));
    assert_eq!(Reader::open(&dir).unwrap().state(), State::Closed);
}

const ROOM: Room =
    Room { records: 64, record_bytes: 256, debug: 4, debug_bytes: 1024, states: 0, state_bytes: 0 };

const CTX: Context = Context { module: 1, team: None, tick: 0, time: Timestamp::ZERO, mirror: false };

fn emit_into(buffer: &mut Buffer, emit: impl FnOnce()) {
    let _sink = install(buffer, CTX);
    emit();
}

/// A tick's debug items of exactly this many bytes, their site already taken care of.
fn debug_items(bytes: usize) -> Buffer {
    let mut buffer = Buffer::new(4096);
    emit_into(&mut buffer, || draw::polyline((0..(bytes - 20) / 8).map(|_| Vec2::ONE), Color::RED));
    buffer.forget_sites();
    assert_eq!(buffer.as_bytes().len(), bytes);
    buffer
}

#[test]
fn the_recorder_stores_what_producers_hand_it() {
    let temp = TempDir::new();
    let dir = temp.join("a");
    let (recorder, [mut a, mut b]) = recorder::start(create(&dir, SMALL), [ROOM; 2], || {}).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for i in 0..50 {
                a.input(0, i, at(i as i64), &vec![i as u8; varied(i) % 200]);
            }
        });
        scope.spawn(|| {
            b.config(ConfigPart::Values, 1, at(0), b"a = 1");
            for i in 0..4 {
                b.message(1, None, i, at(i as i64), &(i as u32));
                b.tick(&tick(1, None, i, at(i as i64)), &mut debug_items(1020));
            }
        });
    });
    let (stats, result) = recorder.stop();
    result.unwrap();
    assert_eq!((stats.records_written, stats.records_dropped, stats.debug_dropped), (59, 0, 0));
    a.input(0, 50, at(50), b"too late");
    let reader = Reader::open(&dir).unwrap();
    assert_eq!((reader.state(), reader.corrupt()), (State::Closed, 0));
    check_inputs(&reader, 0..50, |i| varied(i) % 200);
    let ticks = reader.stream(StreamId::tick(1, None));
    assert_eq!(ticks.len(), 4);
    let Body::Tick(last) = reader.get(ticks[3]).unwrap().body else { panic!() };
    assert_eq!((last.record, last.debug), (tick(1, None, 3, at(3)), debug_items(1020).as_bytes()));
}

/// Prevents: a snapshot takes the room of what replay cannot do without, or one that can never be
/// recorded is tried at every tick and nobody hears of it.
#[test]
fn a_snapshot_has_its_own_room() {
    let temp = TempDir::new();
    let dir = temp.join("a");
    let room = Room { records: 4, states: 2, state_bytes: 1000, ..ROOM };
    static GO: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    fn stall() {
        while !GO.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
    }
    let (recorder, [mut rec]) = recorder::start(create(&dir, SMALL), [room], stall).unwrap();
    let mut state = |key| {
        let value = [key as u32; 200];
        rec.state(1, None, key, at(key as i64), <[u32; 200]>::DESC, |out| value.write(out))
    };
    assert_eq!([1, 2, 3].map(&mut state), [true, true, false]);
    assert_eq!(recorder.stats().records_dropped, 0, "it can be tried again");
    let large = [0_u64; 200];
    assert!(rec.state(1, None, 4, at(4), <[u64; 200]>::DESC, |out| large.write(out)), "no use to try again");
    for i in 0..4 {
        rec.input(0, i, at(i as i64), &[0; 10]);
    }
    let stats = recorder.stats();
    assert_eq!((stats.records_dropped, stats.records_too_large), (0, 1));
    GO.store(true, Ordering::Release);
    recorder.stop().1.unwrap();
    let reader = Reader::open(&dir).unwrap();
    let id = StreamId::message(1, None, reader.type_of::<[u32; 200]>().unwrap().number);
    let Body::Message(last) = reader.get(reader.with_key(id, 2).unwrap()).unwrap().body else { panic!() };
    assert_eq!((reader.stream(id).len(), last.read().ok()), (2, Some([2_u32; 200])));
}

#[test]
fn back_pressure_drops_debug_first_and_counts_it() {
    use std::sync::atomic::AtomicBool;
    static STARTED: AtomicBool = AtomicBool::new(false);
    static GO: AtomicBool = AtomicBool::new(false);
    /// Stands in for a disk that does not keep up.
    fn stall() {
        STARTED.store(true, Ordering::Release);
        while !GO.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
    }
    let temp = TempDir::new();
    let dir = temp.join("a");
    let (recorder, [mut ai, mut vision]) = recorder::start(create(&dir, SMALL), [ROOM; 2], stall).unwrap();
    while !STARTED.load(Ordering::Acquire) {
        std::thread::yield_now();
    }
    // Four debug slots and 64 record slots each.
    for i in 0..10 {
        ai.tick(&tick(1, None, i, at(i as i64)), &mut debug_items(100));
    }
    let stats = recorder.stats();
    assert_eq!((stats.debug_dropped, stats.debug_bytes_dropped, stats.records_dropped), (6, 600, 0));
    for i in 0..60 {
        ai.message(1, None, i, at(i as i64), &(i as u32));
    }
    assert_eq!(recorder.stats().records_dropped, 2, "64 slots took 6 ticks and 58 messages");
    vision.input(0, 0, at(0), &[0; 256]);
    assert_eq!(recorder.stats().records_dropped, 2, "one producer does not use up another's room");
    vision.input(0, 1, at(1), &[0; 257]);
    let stats = recorder.stats();
    assert_eq!((stats.records_dropped, stats.records_too_large), (2, 1), "no slot will ever hold it");
    ai.tick(&tick(1, None, 10, at(10)), &mut debug_items(1028));
    assert_eq!((recorder.stats().debug_dropped, recorder.stats().records_dropped), (7, 3));
    GO.store(true, Ordering::Release);
    let (_, result) = recorder.stop();
    result.unwrap();

    let reader = Reader::open(&dir).unwrap();
    let lost: Vec<bool> = reader
        .stream(StreamId::tick(1, None))
        .iter()
        .map(|number| match reader.get(*number).unwrap().body {
            Body::Tick(tick) => {
                assert_eq!(tick.debug.is_empty(), tick.debug_lost);
                tick.debug_lost
            }
            _ => panic!(),
        })
        .collect();
    assert_eq!(lost, [false, false, false, false, true, true, true, true, true, true]);
}

/// A replay runs much faster than the recorder writes, and must not lose anything.
#[test]
fn a_producer_that_waits_for_room_loses_nothing() {
    let temp = TempDir::new();
    let (recorder, [mut producer]) = recorder::start(create(&temp.join("a"), SMALL), [ROOM], || {}).unwrap();
    for i in 0..2000 {
        producer.wait_for_room();
        // The rings have 64 and 4 slots.
        for part in 0..16 {
            assert!(producer.message(1, None, i * 16 + part, at(i as i64), &(i as u32)));
        }
        producer.tick(&tick(1, None, i, at(i as i64)), &mut debug_items(100));
    }
    let (stats, result) = recorder.stop();
    result.unwrap();
    assert_eq!((stats.records_dropped, stats.debug_dropped), (0, 0));
    assert_eq!(stats.records_written, 2000 * 17);

    // Nobody empties the slots any more.
    for i in 0..100 {
        producer.wait_for_room();
        producer.message(1, None, i, at(0), &1_u32);
    }
    let start = |name| recorder::start(create(&temp.join(name), SMALL), [ROOM], || {}).unwrap();
    let ((b, [in_b]), (c, [in_c])) = (start("b"), start("c"));
    assert!(producer.session() > 0 && producer.session() < in_b.session());
    assert!(in_b.session() < in_c.session());
    b.stop().1.unwrap();
    c.stop().1.unwrap();
}

/// Gives `producer` ticks from `index` on until it has taken everything there is to say about
/// the sites, and returns how many that took.
fn hand_over_sites(producer: &mut recorder::Producer, buffer: &mut Buffer, index: u64) -> u64 {
    for ticks in 1..10_000 {
        producer.tick(&tick(1, None, index + ticks, at((index + ticks) as i64)), buffer);
        buffer.clear();
        if buffer.sites().is_empty() {
            return ticks;
        }
        std::thread::sleep(StdDuration::from_millis(1));
    }
    panic!("never taken")
}

#[test]
fn no_description_of_a_site_is_lost() {
    static GO: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    fn stall() {
        while !GO.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
    }
    let temp = TempDir::new();
    let dir = temp.join("a");
    let (recorder, [mut ai]) = recorder::start(create(&dir, SMALL), [ROOM], stall).unwrap();
    for i in 0..ROOM.records as u64 {
        ai.input(0, i, at(0), b"packet");
    }
    let mut buffer = Buffer::new(4096);
    emit_into(&mut buffer, || {
        for robot in 0..2 {
            plot!("a"[robot], 1.0);
            plot!("b"[robot], 1.0);
            plot!("c"[robot], 1.0);
            plot!("d"[robot], 1.0);
            plot!("e"[robot], 1.0);
            plot!("f"[robot], 1.0);
        }
    });
    let mut expected = Sites::default();
    expected.add(buffer.sites());
    let descriptions = buffer.sites().to_vec();
    // The debug ring takes the items, but there is no slot for the descriptions.
    ai.tick(&tick(1, None, 0, at(0)), &mut buffer);
    assert_eq!((buffer.sites(), recorder.stats().records_dropped), (&descriptions[..], 0));
    buffer.clear();
    GO.store(true, Ordering::Release);
    let ticks = hand_over_sites(&mut ai, &mut buffer, 0);
    assert!(ticks > 1, "one slot of 256 bytes a tick for {} bytes", descriptions.len());
    recorder.stop().1.unwrap();

    let reader = Reader::open(&dir).unwrap();
    assert_eq!(reader.corrupt(), 0);
    let first = reader.with_key(StreamId::tick(1, None), 0).unwrap();
    let Body::Tick(first) = reader.get(first).unwrap().body else { panic!() };
    let names = decode(first.debug).map(|item| {
        let site = reader.sites().get(item.site);
        assert_eq!(site, expected.get(item.site));
        site.unwrap().name
    });
    assert_eq!(names.collect::<String>(), "abcdefabcdef");
}

#[test]
fn a_description_larger_than_a_slot_does_not_block_the_others() {
    let temp = TempDir::new();
    let dir = temp.join("a");
    let (recorder, [mut ai]) = recorder::start(create(&dir, SMALL), [ROOM], || {}).unwrap();
    let mut buffer = Buffer::new(4096);
    macro_rules! ten {
        ($text:literal) => {
            concat!($text, $text, $text, $text, $text, $text, $text, $text, $text, $text)
        };
    }
    emit_into(&mut buffer, || {
        record::layer(ten!("a name of thirty characters..."), || {});
        plot!("short", 1.0);
    });
    hand_over_sites(&mut ai, &mut buffer, 0);
    let (stats, result) = recorder.stop();
    result.unwrap();
    assert_eq!((stats.records_too_large, stats.records_dropped), (1, 0));
    let reader = Reader::open(&dir).unwrap();
    assert_eq!(reader.sites().iter().map(|(_, site)| site.name).collect::<Vec<_>>(), ["short"]);
}

#[test]
fn a_reader_sees_that_a_tick_overflowed_its_buffer() {
    let temp = TempDir::new();
    let dir = temp.join("a");
    let (recorder, [mut ai]) = recorder::start(create(&dir, SMALL), [ROOM], || {}).unwrap();
    // Nothing fits, one of two fits, everything fits.
    for (index, capacity) in [10, 40, 100].into_iter().enumerate() {
        let mut buffer = Buffer::new(capacity);
        emit_into(&mut buffer, || (0..2).for_each(|_| draw::circle(Vec2::ZERO, 1.0, Color::RED)));
        ai.tick(&tick(1, None, index as u64, at(index as i64)), &mut buffer);
    }
    recorder.stop().1.unwrap();
    let reader = Reader::open(&dir).unwrap();
    let ticks = reader.stream(StreamId::tick(1, None)).iter().map(|number| {
        let Body::Tick(tick) = reader.get(*number).unwrap().body else { panic!() };
        (tick.debug.len(), tick.debug_cut, tick.debug_lost)
    });
    assert_eq!(ticks.collect::<Vec<_>>(), [(0, true, false), (32, true, false), (64, false, false)]);
}

#[test]
fn a_disk_failure_stops_the_recording_but_not_the_producers() {
    let temp = TempDir::new();
    let dir = temp.join("a");
    let writer = create(&dir, SMALL);
    // The next segment cannot be created over this one.
    fs::write(dir.join("000001.seg"), b"in the way").unwrap();
    let (recorder, [mut vision]) = recorder::start(writer, [ROOM], || {}).unwrap();
    let mut sent = 0;
    while !recorder.stats().failed {
        vision.input(0, sent, at(sent as i64), &[0; 200]);
        sent += 1;
    }
    vision.input(0, sent, at(sent as i64), &[0; 200]);
    let (stats, result) = recorder.stop();
    assert!(matches!(result, Err(Error::Io(_))));
    assert_eq!(stats.records_written + stats.records_dropped, sent + 1);
    let reader = Reader::open(&dir).unwrap();
    assert_eq!(reader.stream(StreamId::input(0)).len() as u64, stats.records_written);
}

#[test]
fn a_panic_on_the_recorder_thread_shows_in_the_stats() {
    let temp = TempDir::new();
    let writer = create(&temp.join("a"), SMALL);
    let (recorder, [mut vision]) = recorder::start(writer, [ROOM], || panic!("on purpose")).unwrap();
    wait_for("the panic to be noticed", || recorder.stats().failed);
    vision.input(0, 0, at(0), b"nobody is listening");
    assert!(matches!(recorder.stop().1, Err(Error::Io(_))));
    let reader = Reader::open(&temp.join("a")).unwrap();
    wait_for("the lock to be free", || reader.state() == State::Crashed);
}

#[test]
fn pruning_takes_the_oldest_and_leaves_live_sessions() {
    let temp = TempDir::new();
    let segment = SMALL.bytes as u64;
    // Unix time is not the time of the records, which in a replay can be anything.
    let create = |name: &str, created| {
        Writer::create(&temp.join(name), created, at(-created.as_nanos()), "", SMALL).unwrap()
    };
    let live = create("s0", at(1_000));
    for (name, ms) in [("s3", 4_000), ("s1", 2_000), ("s4", 5_000), ("s2", 3_000)] {
        create(name, at(ms)).close();
    }
    fs::create_dir(temp.join("not a session")).unwrap();
    fs::create_dir(temp.join("half.deleting")).unwrap();
    let names = || -> Vec<String> {
        let sessions = sessions::list(&temp.0).unwrap();
        sessions.iter().map(|s| s.path.file_name().unwrap().to_str().unwrap().to_owned()).collect()
    };
    assert_eq!(names(), ["s4", "s3", "s2", "s1", "s0"]);
    let session = &sessions::list(&temp.0).unwrap()[4];
    assert_eq!((session.live, session.bytes, session.version), (true, segment, Some(FORMAT_VERSION)));
    assert_eq!(session.created, at(1_000));

    let pruned = sessions::prune(&temp.0, 10, u64::MAX).unwrap();
    assert_eq!((pruned.deleted, pruned.failed), (0, 0));
    assert!(!temp.join("half.deleting").exists(), "an interrupted deletion is finished");
    assert_eq!(sessions::prune(&temp.0, 4, u64::MAX).unwrap().deleted, 1);
    assert_eq!(names(), ["s4", "s3", "s2", "s0"], "the live one is the oldest and stays");
    let pruned = sessions::prune(&temp.0, 10, 3 * segment).unwrap();
    assert_eq!((pruned.deleted, pruned.bytes), (1, segment));
    assert_eq!(sessions::prune(&temp.0, 0, 0).unwrap().deleted, 2);
    assert_eq!(names(), ["s0"]);
    assert!(temp.join("not a session").exists());
    drop(live);
    wait_for("its writer to be gone", || sessions::prune(&temp.0, 0, 0).unwrap().deleted == 1);
}

/// Prevents: a session that cannot be opened is missing in the list, or looks like any other.
#[test]
fn listing_tells_which_sessions_can_be_read() {
    let temp = TempDir::new();
    create(&temp.join("ours"), SMALL).close();
    let file = fs::read(temp.join("ours").join("000000.seg")).unwrap();
    let session = |name: &str, bytes: &[u8]| {
        fs::create_dir(temp.join(name)).unwrap();
        fs::write(temp.join(name).join("000000.seg"), bytes).unwrap();
    };
    let mut newer = file.clone();
    newer[8..12].copy_from_slice(&(FORMAT_VERSION + 1).to_le_bytes());
    session("newer", &newer);
    session("cut in the header", &file[..39]);
    session("only a header", &file[..40]);
    let damaged = [b"X", &file[1..]].concat();
    session("no magic", &damaged);
    session("being created", &[0; 4096]);
    session("empty", b"");

    let mut listed: Vec<_> = sessions::list(&temp.0)
        .unwrap()
        .into_iter()
        .map(|s| (s.path.file_name().unwrap().to_str().unwrap().to_owned(), s.version))
        .collect();
    listed.sort_unstable();
    let expected = [
        ("cut in the header", None),
        ("newer", Some(FORMAT_VERSION + 1)),
        ("no magic", None),
        ("only a header", Some(FORMAT_VERSION)),
        ("ours", Some(FORMAT_VERSION)),
    ];
    assert_eq!(listed, expected.map(|(name, version)| (name.to_owned(), version)));

    // Nobody knows how old the damaged ones are, so they are not the first to go.
    assert_eq!(sessions::prune(&temp.0, 0, 0).unwrap().deleted, 3);
    let left: Vec<_> = sessions::list(&temp.0).unwrap().iter().map(|s| s.version).collect();
    assert_eq!(left, [None, None]);
}

/// Names and contents.
type Files = &'static [(&'static str, &'static [u8])];

#[test]
fn pruning_removes_what_a_writer_left_that_died_while_creating() {
    let temp = TempDir::new();
    let session = |name: &str, files: Files| {
        fs::create_dir(temp.join(name)).unwrap();
        for (file, bytes) in files {
            fs::write(temp.join(name).join(file), bytes).unwrap();
        }
    };
    session("locked", &[("lock", b"")]);
    session("empty segment", &[("lock", b""), ("000000.seg", b"")]);
    session("no magic", &[("lock", b""), ("000000.seg", &[0; 4096])]);
    let keep: [(&str, Files); 5] = [
        ("empty", &[]),
        ("no lock", &[("000000.seg", &[0; 4096])]),
        ("later segment", &[("lock", b""), ("000001.seg", &[0; 4096])]),
        ("damaged", &[("lock", b""), ("000000.seg", b"XYRREC\r\n and more")]),
        ("being created", &[("lock", b""), ("000000.seg", &[0; 4096])]),
    ];
    for (name, files) in keep {
        session(name, files);
    }
    let lock = fs::File::open(temp.join("being created").join("lock")).unwrap();
    lock.lock().unwrap();
    assert_eq!(sessions::prune(&temp.0, 0, 0).unwrap().failed, 0);
    let mut left: Vec<_> = fs::read_dir(&temp.0)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort_unstable();
    let mut expected = keep.map(|(name, _)| name);
    expected.sort_unstable();
    assert_eq!(left, expected);
}

/// Out of file descriptors, for one. Here the lock is a link to itself, which works for root.
#[cfg(unix)]
#[test]
fn a_lock_that_cannot_be_opened_counts_as_held() {
    let temp = TempDir::new();
    let dir = temp.join("a");
    create(&dir, SMALL).close();
    fs::remove_file(dir.join("lock")).unwrap();
    assert!(!sessions::list(&temp.0).unwrap()[0].live, "no lock, no writer");
    std::os::unix::fs::symlink("lock", dir.join("lock")).unwrap();
    assert!(sessions::list(&temp.0).unwrap()[0].live);
    assert_eq!(sessions::prune(&temp.0, 0, 0).unwrap().deleted, 0);
}

/// Run it on a file system of a megabyte or so; without the reservation it ends in SIGBUS:
///
/// ```sh
/// mkdir /tmp/small && sudo mount -t tmpfs -o size=1m,mode=777 tmpfs /tmp/small
/// TYR_SMALL_DISK=/tmp/small cargo test -p record a_full_disk -- --ignored
/// sudo umount /tmp/small
/// ```
#[test]
#[ignore = "needs a small file system in TYR_SMALL_DISK"]
fn a_full_disk_is_an_error() {
    let dir = PathBuf::from(std::env::var_os("TYR_SMALL_DISK").unwrap()).join("session");
    let _ = fs::remove_dir_all(&dir);
    let mut writer = create(&dir, SegmentSize { bytes: 256 << 10, rows: 256 });
    let mut written = 0;
    let error = loop {
        match writer.input(0, written, at(written as i64), &[7; 1000]) {
            Ok(()) => written += 1,
            Err(error) => break error,
        }
        assert!(written < 1_000_000, "the disk is not small");
    };
    assert!(matches!(&error, Error::Io(error) if error.kind() == std::io::ErrorKind::StorageFull), "{error}");
    drop(writer);
    let reader = Reader::open(&dir).unwrap();
    assert_eq!((reader.state(), reader.records()), (State::Crashed, written + 1));
    fs::remove_dir_all(&dir).unwrap();
}
