//! Reads the league's game logs: every packet of a match with the time it was received.
//!
//! The format is `SSL_LOG_FILE` version 1. All numbers are big-endian.
//!
//! | Bytes | Content |
//! |---|---|
//! | 12 | `"SSL_LOG_FILE"` |
//! | 4 | version, 1 |
//! | then, per message: 8 | receive time, Unix nanoseconds |
//! | 4 | message type |
//! | 4 | payload length `n` |
//! | `n` | the packet as it came from the network |
//!
//! Published logs are usually gzipped, which [`open`] sees from the content.

use std::fmt;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

use base::Timestamp;
use flate2::bufread::MultiGzDecoder;

use crate::convert::MAX_TIME;

const MAGIC: &[u8; 12] = b"SSL_LOG_FILE";
const VERSION: i32 = 1;

/// More than any datagram, so only a damaged file asks for it.
const MAX_PAYLOAD: usize = 1 << 20;

/// Which protocol a message is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageType {
    /// The league's vision protocol before 2014. The geometry differs from today's.
    Vision2010,
    /// For [`proto::referee::decode`].
    Referee,
    /// For [`proto::vision::decode`].
    Vision,
    /// `proto::tracker`.
    Tracker,
    /// Any other number, as it is in the file.
    Other(i32),
}

/// One received packet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Message<'a> {
    pub time: Timestamp,
    pub kind: MessageType,
    /// Not checked in any way.
    pub bytes: &'a [u8],
}

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// The file does not start like a game log.
    NotALog,
    Version(i32),
    /// The file ends inside a message. Everything before it was read.
    Truncated,
    /// A length that is negative or that no packet has.
    Length(i32),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::NotALog => write!(f, "not an SSL game log"),
            Self::Version(version) => write!(f, "game log version {version}, only {VERSION} is supported"),
            Self::Truncated => write!(f, "the game log ends inside a message"),
            Self::Length(length) => write!(f, "damaged game log: a message of {length} bytes"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        // Both `read_exact` and a cut gzip stream say this.
        if e.kind() == io::ErrorKind::UnexpectedEof { Self::Truncated } else { Self::Io(e) }
    }
}

/// A log file, compressed or not.
pub enum LogFile {
    Plain(BufReader<File>),
    Gzip(Box<BufReader<MultiGzDecoder<BufReader<File>>>>),
}

impl Read for LogFile {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(file) => file.read(out),
            Self::Gzip(file) => file.read(out),
        }
    }
}

/// Opens a log for reading from the start.
pub fn open(path: &Path) -> Result<Reader<LogFile>, Error> {
    let mut file = BufReader::with_capacity(1 << 16, File::open(path)?);
    let gzip = file.fill_buf()?.starts_with(&[0x1f, 0x8b]);
    Reader::new(if gzip {
        LogFile::Gzip(Box::new(BufReader::with_capacity(1 << 16, MultiGzDecoder::new(file))))
    } else {
        LogFile::Plain(file)
    })
}

/// Reads the messages in file order. It makes many small reads, so give it a buffered input.
pub struct Reader<R> {
    input: R,
    payload: Vec<u8>,
    done: bool,
}

impl<R: Read> Reader<R> {
    /// Reads and checks the file header.
    pub fn new(mut input: R) -> Result<Self, Error> {
        let mut magic = [0; MAGIC.len()];
        match input.read_exact(&mut magic) {
            Ok(()) if magic == *MAGIC => {}
            Err(e) if e.kind() != io::ErrorKind::UnexpectedEof => return Err(Error::Io(e)),
            _ => return Err(Error::NotALog),
        }
        let mut version = [0; 4];
        input.read_exact(&mut version)?;
        match i32::from_be_bytes(version) {
            VERSION => Ok(Self { input, payload: Vec::new(), done: false }),
            other => Err(Error::Version(other)),
        }
    }

    /// The next message, or `None` at the end. After an error there are no more, since nothing
    /// in the file says where the next one starts.
    ///
    /// Blank messages and the index that some tools append are skipped, and so is a message with
    /// a receive time before 1970 or after 2255.
    #[allow(clippy::should_implement_trait)] // The message borrows from the reader.
    pub fn next(&mut self) -> Result<Option<Message<'_>>, Error> {
        if self.done {
            return Ok(None);
        }
        // Cleared again when a message was read whole.
        self.done = true;
        let Some((time, kind)) = self.read_message()? else { return Ok(None) };
        self.done = false;
        Ok(Some(Message { time, kind, bytes: &self.payload }))
    }

    fn read_message(&mut self) -> Result<Option<(Timestamp, MessageType)>, Error> {
        loop {
            // The end of the file is fine here and nowhere else.
            let mut header = [0; 16];
            let first = loop {
                match self.input.read(&mut header) {
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    result => break result?,
                }
            };
            if first == 0 {
                return Ok(None);
            }
            self.input.read_exact(&mut header[first..])?;
            let [time_high, time_low, kind, length] = [0, 4, 8, 12]
                .map(|at| i32::from_be_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]));
            let time = i64::from(time_high) << 32 | i64::from(time_low as u32);
            let size = usize::try_from(length).map_err(|_| Error::Length(length))?;

            let kind = match kind {
                // Blank, and an index of the whole file, which can be longer than any packet.
                0 | 6 => {
                    let skipped = io::copy(&mut (&mut self.input).take(size as u64), &mut io::sink())?;
                    if skipped < size as u64 {
                        return Err(Error::Truncated);
                    }
                    continue;
                }
                2 => MessageType::Vision2010,
                3 => MessageType::Referee,
                4 => MessageType::Vision,
                5 => MessageType::Tracker,
                other => MessageType::Other(other),
            };
            if size > MAX_PAYLOAD {
                return Err(Error::Length(length));
            }
            self.payload.resize(size, 0);
            self.input.read_exact(&mut self.payload)?;
            if !(0..MAX_TIME).contains(&time) {
                continue;
            }
            return Ok(Some((Timestamp::from_nanos(time), kind)));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use base::rng::Rng;
    use flate2::Compression;
    use flate2::write::GzEncoder;

    use super::*;

    fn header(version: i32) -> Vec<u8> {
        [&MAGIC[..], &version.to_be_bytes()].concat()
    }

    fn message(log: &mut Vec<u8>, time: i64, kind: i32, payload: &[u8]) {
        log.extend(time.to_be_bytes());
        log.extend(kind.to_be_bytes());
        log.extend((payload.len() as i32).to_be_bytes());
        log.extend(payload);
    }

    fn sample() -> Vec<u8> {
        let mut log = header(1);
        message(&mut log, 1_750_000_000_000_000_001, 4, b"vision");
        message(&mut log, 1_750_000_000_000_000_002, 0, b"blank");
        message(&mut log, 1_750_000_000_000_000_003, 3, b"referee");
        message(&mut log, 1_750_000_000_000_000_004, 5, b"");
        message(&mut log, 1_750_000_000_000_000_005, 9, b"new");
        message(&mut log, 1_750_000_000_000_000_006, 2, b"old");
        message(&mut log, -1, 6, &vec![1; MAX_PAYLOAD + 1]);
        log
    }

    type Owned = (i64, MessageType, Vec<u8>);

    fn read_all<R: Read>(reader: &mut Reader<R>) -> (Vec<Owned>, Option<Error>) {
        let mut out = Vec::new();
        loop {
            match reader.next() {
                Ok(Some(m)) => out.push((m.time.as_nanos(), m.kind, m.bytes.to_vec())),
                Ok(None) => return (out, None),
                Err(e) => return (out, Some(e)),
            }
        }
    }

    fn check_sample<R: Read>(mut reader: Reader<R>) {
        let (messages, error) = read_all(&mut reader);
        assert!(error.is_none(), "{error:?}");
        let expected = [
            (1, MessageType::Vision, &b"vision"[..]),
            (3, MessageType::Referee, b"referee"),
            (4, MessageType::Tracker, b""),
            (5, MessageType::Other(9), b"new"),
            (6, MessageType::Vision2010, b"old"),
        ]
        .map(|(ns, kind, bytes)| (1_750_000_000_000_000_000 + ns, kind, bytes.to_vec()));
        assert_eq!(messages, expected);
    }

    #[test]
    fn the_layout_by_hand() {
        let bytes = b"SSL_LOG_FILE\0\0\0\x01\0\0\0\x01\0\0\0\x02\0\0\0\x04\0\0\0\x02ab";
        let mut reader = Reader::new(&bytes[..]).unwrap();
        let expected =
            Message { time: Timestamp::from_nanos((1 << 32) + 2), kind: MessageType::Vision, bytes: b"ab" };
        assert_eq!(reader.next().unwrap(), Some(expected));
        assert_eq!(reader.next().unwrap(), None);
    }

    #[test]
    fn messages_in_order() {
        check_sample(Reader::new(&sample()[..]).unwrap());
    }

    /// Hands out one byte at a time, as a decompressor may.
    struct Trickle<'a>(&'a [u8]);
    impl Read for Trickle<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let len = out.len().min(1);
            self.0.read(&mut out[..len])
        }
    }

    #[test]
    fn short_reads() {
        check_sample(Reader::new(Trickle(&sample())).unwrap());
    }

    #[test]
    fn plain_and_gzipped_files() {
        let dir = std::env::temp_dir().join(format!("tyr-gamelog-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // The name says nothing about the content.
        let plain = dir.join("plain.log.gz");
        std::fs::write(&plain, sample()).unwrap();
        check_sample(open(&plain).unwrap());

        // Two members, as when compressed logs are joined.
        let mut gzip = Vec::new();
        let log = sample();
        for part in [&log[..50], &log[50..]] {
            let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
            encoder.write_all(part).unwrap();
            gzip.extend(encoder.finish().unwrap());
        }
        let path = dir.join("zipped.log");
        std::fs::write(&path, &gzip).unwrap();
        check_sample(open(&path).unwrap());

        let cut = dir.join("cut.log");
        std::fs::write(&cut, &gzip[..gzip.len() - 20]).unwrap();
        let (_, error) = read_all(&mut open(&cut).unwrap());
        assert!(matches!(error, Some(Error::Truncated)), "{error:?}");

        let empty = dir.join("empty.log");
        std::fs::write(&empty, []).unwrap();
        assert!(matches!(open(&empty), Err(Error::NotALog)));
        assert!(matches!(open(&dir.join("missing")), Err(Error::Io(_))));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn bad_headers() {
        assert!(matches!(Reader::new(&b"SSL_LOG_FIL"[..]), Err(Error::NotALog)));
        assert!(matches!(Reader::new(&b"SSL_LOG_FILM\0\0\0\x01"[..]), Err(Error::NotALog)));
        assert!(matches!(Reader::new(&b"SSL_LOG_FILE\0\0"[..]), Err(Error::Truncated)));
        assert!(matches!(Reader::new(&header(2)[..]), Err(Error::Version(2))));
        assert_eq!(Reader::new(&header(1)[..]).unwrap().next().unwrap(), None);
    }

    #[test]
    fn a_cut_file_gives_what_came_before() {
        let mut log = header(1);
        message(&mut log, 1, 4, b"first");
        let whole = log.len();
        message(&mut log, 2, 4, b"second");
        for len in whole + 1..log.len() {
            let mut reader = Reader::new(&log[..len]).unwrap();
            let (messages, error) = read_all(&mut reader);
            assert_eq!(messages.len(), 1, "{len}");
            assert!(matches!(error, Some(Error::Truncated)), "{len}: {error:?}");
            assert_eq!(reader.next().unwrap(), None);
        }
    }

    #[test]
    fn a_length_field_is_not_trusted() {
        for length in [-1, i32::MIN, MAX_PAYLOAD as i32 + 1, i32::MAX] {
            let mut log = header(1);
            message(&mut log, 1, 4, b"");
            let end = log.len();
            log[end - 4..].copy_from_slice(&length.to_be_bytes());
            let mut reader = Reader::new(&log[..]).unwrap();
            assert!(matches!(reader.next(), Err(Error::Length(l)) if l == length));
            assert!(reader.payload.capacity() == 0);
        }
        // An index that claims more than there is.
        let mut log = header(1);
        message(&mut log, 1, 6, b"index");
        log.pop();
        assert!(matches!(Reader::new(&log[..]).unwrap().next(), Err(Error::Truncated)));
    }

    #[test]
    fn a_message_with_a_bad_time_is_skipped() {
        for bad in [-1, i64::MIN, 9_000_000_000_000_000_000, i64::MAX] {
            let mut log = header(1);
            message(&mut log, 0, 4, b"first");
            message(&mut log, bad, 4, b"longer than the others");
            message(&mut log, 8_999_999_999_999_999_999, 3, b"third");
            let (messages, error) = read_all(&mut Reader::new(&log[..]).unwrap());
            assert!(error.is_none(), "{error:?}");
            let expected = [
                (0, MessageType::Vision, b"first".to_vec()),
                (8_999_999_999_999_999_999, MessageType::Referee, b"third".to_vec()),
            ];
            assert_eq!(messages, expected, "{bad}");
        }
    }

    #[test]
    fn random_bytes_never_panic() {
        testkit::for_seeds(2000, |seed| {
            let mut rng = Rng::new(seed);
            let mut log = header(1);
            message(&mut log, 5, 4, b"payload");
            message(&mut log, 6, 3, b"payload");
            // Half the time damage a good log, or else the header rarely survives.
            if seed % 2 == 0 {
                for _ in 0..4 {
                    let at = 16 + rng.below(log.len() as u32 - 16) as usize;
                    log[at] = rng.next_u64() as u8;
                }
            } else {
                log.extend((0..rng.below(200)).map(|_| rng.next_u64() as u8));
            }
            if let Ok(mut reader) = Reader::new(&log[..]) {
                let (messages, _) = read_all(&mut reader);
                assert!(messages.iter().all(|&(time, ..)| (0..MAX_TIME).contains(&time)));
            }
        });
    }
}
