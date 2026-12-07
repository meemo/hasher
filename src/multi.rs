//! Running several hash functions over one pass of the input.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::mpsc::sync_channel;
use std::sync::Arc;
use std::thread;
use std::time::SystemTime;

use crate::algorithm::{Algorithm, HashFunction};
use crate::Error;

/// How much input is read at a time. Memory use is a handful of blocks no
/// matter how large the input is.
const BLOCK: usize = 1 << 20;

/// Blocks that may queue up in front of each worker thread.
const QUEUE: usize = 2;

/// The results of one hashing pass: one digest per algorithm, in the order
/// the algorithms were given.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Digests(Vec<(Algorithm, Vec<u8>)>);

impl Digests {
    /// The digest for the algorithm with this name.
    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.0
            .iter()
            .find(|(a, _)| a.name() == name)
            .map(|(_, d)| d.as_slice())
    }

    /// The digest for the algorithm with this name, as lowercase hex.
    pub fn hex(&self, name: &str) -> Option<String> {
        self.get(name).map(hex::encode)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Algorithm, &[u8])> {
        self.0.iter().map(|(a, d)| (a, d.as_slice()))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Computes any number of hashes while reading the input once.
///
/// A `Hasher` can be reused: every method that returns [`Digests`] leaves it
/// ready for the next input.
pub struct Hasher {
    slots: Vec<(Algorithm, Box<dyn HashFunction>)>,
    threads: usize,
}

impl Hasher {
    /// A hasher for the given algorithms. Duplicates are dropped.
    pub fn new<I>(algorithms: I) -> Self
    where
        I: IntoIterator<Item = Algorithm>,
    {
        let mut slots: Vec<(Algorithm, Box<dyn HashFunction>)> = Vec::new();
        for algorithm in algorithms {
            if !slots.iter().any(|(a, _)| *a == algorithm) {
                let hasher = algorithm.hasher();
                slots.push((algorithm, hasher));
            }
        }
        let threads = thread::available_parallelism().map_or(1, |n| n.get());
        Self { slots, threads }
    }

    /// Limit the number of threads used for one input (at least 1). The
    /// default is the number of CPUs. Threads are only used by the reader
    /// based methods, and only for inputs larger than one block.
    pub fn with_threads(mut self, threads: usize) -> Self {
        self.threads = threads.max(1);
        self
    }

    pub fn algorithms(&self) -> impl Iterator<Item = &Algorithm> {
        self.slots.iter().map(|(a, _)| a)
    }

    /// Feed input to every algorithm, on the calling thread.
    pub fn update(&mut self, data: &[u8]) {
        for (_, hasher) in &mut self.slots {
            hasher.update(data);
        }
    }

    /// Take the digests of everything fed so far and reset.
    pub fn finalize(&mut self) -> Digests {
        Digests(
            self.slots
                .iter_mut()
                .map(|(algorithm, hasher)| (algorithm.clone(), hasher.finalize_reset()))
                .collect(),
        )
    }

    /// Hash a byte slice.
    pub fn hash_bytes(&mut self, data: &[u8]) -> Digests {
        self.update(data);
        self.finalize()
    }

    /// Hash everything `reader` yields. Returns the number of bytes read.
    pub fn hash_reader<R: Read>(&mut self, reader: R) -> io::Result<(u64, Digests)> {
        self.pump(reader, None)
    }

    /// Copy `reader` to `writer`, hashing the bytes on the way through, so
    /// the digests describe exactly what was written.
    pub fn copy<R: Read, W: Write>(
        &mut self,
        reader: R,
        mut writer: W,
    ) -> io::Result<(u64, Digests)> {
        self.pump(reader, Some(&mut writer))
    }

    /// Hash a regular file. Returns its size.
    ///
    /// Fails with [`Error::NotAFile`] for anything that is not a regular
    /// file and with [`Error::FileChanged`] if the file was modified while
    /// it was being read.
    pub fn hash_file(&mut self, path: &Path) -> Result<(u64, Digests), Error> {
        let file = open_regular(path)?;
        let before = Stamp::of(&file)?;
        let (size, digests) = self.hash_reader(&file)?;
        if Stamp::of(&file)? != before || size != before.len {
            return Err(Error::FileChanged);
        }
        Ok((size, digests))
    }

    fn pump<R: Read>(
        &mut self,
        reader: R,
        sink: Option<&mut dyn Write>,
    ) -> io::Result<(u64, Digests)> {
        match self.pump_blocks(reader, sink) {
            Ok(total) => Ok((total, self.finalize())),
            Err(e) => {
                // Do not let a half-fed state leak into the next input.
                self.finalize();
                Err(e)
            }
        }
    }

    fn pump_blocks<R: Read>(
        &mut self,
        mut reader: R,
        mut sink: Option<&mut dyn Write>,
    ) -> io::Result<u64> {
        let mut total = 0u64;
        let mut block = Vec::with_capacity(BLOCK);
        read_block(&mut reader, &mut block)?;

        let workers = self.threads.min(self.slots.len());
        if workers <= 1 || block.len() < BLOCK {
            // Small input or nothing to run in parallel.
            while !block.is_empty() {
                if let Some(sink) = sink.as_mut() {
                    sink.write_all(&block)?;
                }
                self.update(&block);
                total += block.len() as u64;
                if block.len() < BLOCK {
                    break;
                }
                read_block(&mut reader, &mut block)?;
            }
            return Ok(total);
        }

        // Each worker owns a share of the algorithms for the duration of the
        // input and receives every block. A panic in a worker propagates
        // when the scope ends.
        let per_worker = self.slots.len().div_ceil(workers);
        thread::scope(|scope| {
            let mut queues = Vec::with_capacity(workers);
            for group in self.slots.chunks_mut(per_worker) {
                let (tx, rx) = sync_channel::<Arc<Vec<u8>>>(QUEUE);
                queues.push(tx);
                scope.spawn(move || {
                    for block in rx {
                        for (_, hasher) in group.iter_mut() {
                            hasher.update(&block);
                        }
                    }
                });
            }

            loop {
                if block.is_empty() {
                    break;
                }
                if let Some(sink) = sink.as_mut() {
                    sink.write_all(&block)?;
                }
                total += block.len() as u64;
                let last = block.len() < BLOCK;
                let shared = Arc::new(block);
                for queue in &queues {
                    // Fails only if the worker died; the scope reports that.
                    let _ = queue.send(Arc::clone(&shared));
                }
                if last {
                    break;
                }
                block = Vec::with_capacity(BLOCK);
                read_block(&mut reader, &mut block)?;
            }
            Ok(total)
        })
    }
}

/// Fill `block` with the next `BLOCK` bytes of `reader`; fewer means the
/// input has ended.
fn read_block<R: Read>(reader: &mut R, block: &mut Vec<u8>) -> io::Result<()> {
    block.clear();
    reader.by_ref().take(BLOCK as u64).read_to_end(block)?;
    Ok(())
}

/// Open `path` for reading if it is a regular file.
///
/// The type is checked before opening, because opening a device can have
/// side effects, and again on the open handle, because the path may have
/// been swapped in between. On Unix the open itself never blocks: a FIFO
/// swapped in at that moment is rejected by the second check instead of
/// hanging the run until someone writes to it.
pub fn open_regular(path: &Path) -> Result<File, Error> {
    open(path, true)
}

/// Like [`open_regular`], but fails if `path` itself is a symbolic link.
/// Links in the directories leading to it are still followed.
pub fn open_regular_no_follow(path: &Path) -> Result<File, Error> {
    open(path, false)
}

fn open(path: &Path, follow: bool) -> Result<File, Error> {
    let metadata = if follow {
        fs::metadata(path)?
    } else {
        fs::symlink_metadata(path)?
    };
    if !metadata.is_file() {
        return Err(Error::NotAFile);
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Non-blocking has no effect on reading a regular file.
        let no_follow = if follow { 0 } else { libc::O_NOFOLLOW };
        options.custom_flags(libc::O_NONBLOCK | no_follow);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::NotAFile);
    }
    Ok(file)
}

/// What is compared to tell whether a file changed while it was read.
#[derive(PartialEq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
}

impl Stamp {
    fn of(file: &File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        Ok(Self {
            len: metadata.len(),
            // Not every filesystem records modification times.
            modified: metadata.modified().ok(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn algorithms(names: &[&str]) -> Vec<Algorithm> {
        names.iter().map(|n| Algorithm::parse(n).unwrap()).collect()
    }

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn known_value() {
        let mut hasher = Hasher::new(algorithms(&["sha256", "md5"]));
        let digests = hasher.hash_bytes(b"hello");
        assert_eq!(digests.len(), 2);
        assert_eq!(
            digests.hex("sha256").unwrap(),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        assert_eq!(
            digests.hex("md5").unwrap(),
            "5d41402abc4b2a76b9719d911017c592"
        );
        assert!(digests.get("sha1").is_none());
    }

    #[test]
    fn no_algorithms() {
        let mut hasher = Hasher::new([]);
        let (size, digests) = hasher.hash_reader(Cursor::new(vec![0u8; 10])).unwrap();
        assert_eq!(size, 10);
        assert!(digests.is_empty());
    }

    #[test]
    fn duplicates_are_dropped() {
        let hasher = Hasher::new(algorithms(&[
            "sha256",
            "md5",
            "sha256",
            "shake256_512",
            "shake256",
        ]));
        let names: Vec<_> = hasher.algorithms().map(|a| a.name()).collect();
        assert_eq!(names, ["sha256", "md5", "shake256"]);
    }

    #[test]
    fn reuse() {
        let mut hasher = Hasher::new(algorithms(&["sha256"]));
        let first = hasher.hash_bytes(b"first");
        let second = hasher.hash_bytes(b"second");
        assert_ne!(first, second);
        assert_eq!(hasher.hash_bytes(b"first"), first);
    }

    /// Sizes around the block boundaries, with and without worker threads:
    /// all paths must agree with a plain one-shot hash.
    #[test]
    fn threaded_and_sequential_agree() {
        let names = [
            "crc32",
            "xxh3_128",
            "md5",
            "sha1",
            "sha256",
            "sha3_256",
            "blake3_512",
            "shake128",
        ];
        for len in [0, 1, BLOCK - 1, BLOCK, BLOCK + 1, 3 * BLOCK, 3 * BLOCK + 17] {
            let data = pattern(len);
            let expected = Hasher::new(algorithms(&names)).hash_bytes(&data);
            for threads in [1, 3, 64] {
                let mut hasher = Hasher::new(algorithms(&names)).with_threads(threads);
                let (size, digests) = hasher.hash_reader(Cursor::new(&data)).unwrap();
                assert_eq!(size, len as u64);
                assert_eq!(digests, expected, "len {len}, {threads} threads");
            }
        }
    }

    /// Every built-in algorithm through the threaded path.
    #[test]
    fn all_algorithms_threaded() {
        let all: Vec<Algorithm> = Algorithm::builtin().collect();
        let data = pattern(BLOCK + 4096);
        let expected = Hasher::new(all.clone()).hash_bytes(&data);
        let (_, digests) = Hasher::new(all)
            .with_threads(8)
            .hash_reader(Cursor::new(&data))
            .unwrap();
        assert_eq!(digests, expected);
        assert_eq!(digests.len(), Algorithm::builtin().count());
    }

    /// A reader that returns a few bytes at a time must give the same result.
    #[test]
    fn short_reads() {
        struct Trickle<'a>(&'a [u8]);
        impl Read for Trickle<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let n = self.0.len().min(buf.len()).min(4099);
                buf[..n].copy_from_slice(&self.0[..n]);
                self.0 = &self.0[n..];
                Ok(n)
            }
        }

        let data = pattern(2 * BLOCK + 5);
        let names = ["crc32", "sha256", "blake3"];
        let expected = Hasher::new(algorithms(&names)).hash_bytes(&data);
        let (size, digests) = Hasher::new(algorithms(&names))
            .hash_reader(Trickle(&data))
            .unwrap();
        assert_eq!(size, data.len() as u64);
        assert_eq!(digests, expected);
    }

    #[test]
    fn copy_writes_what_it_hashes() {
        let data = pattern(2 * BLOCK + 123);
        let mut hasher = Hasher::new(algorithms(&["sha256", "xxh3_64"]));
        let mut out = Vec::new();
        let (size, digests) = hasher.copy(Cursor::new(&data), &mut out).unwrap();
        assert_eq!(size, data.len() as u64);
        assert_eq!(out, data);
        assert_eq!(digests, hasher.hash_bytes(&data));
    }

    #[test]
    fn read_error_resets_state() {
        struct Failing(usize);
        impl Read for Failing {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.0 == 0 {
                    return Err(io::Error::other("boom"));
                }
                let n = self.0.min(buf.len());
                buf[..n].fill(7);
                self.0 -= n;
                Ok(n)
            }
        }

        let mut hasher = Hasher::new(algorithms(&["sha256", "md5"]));
        assert!(hasher.hash_reader(Failing(2 * BLOCK)).is_err());
        assert_eq!(
            hasher.hash_bytes(b"hello").hex("md5").unwrap(),
            "5d41402abc4b2a76b9719d911017c592"
        );
    }

    #[test]
    fn hash_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        std::fs::write(&path, b"test file content").unwrap();

        let mut hasher = Hasher::new(algorithms(&["sha256"]));
        let (size, digests) = hasher.hash_file(&path).unwrap();
        assert_eq!(size, 17);
        assert_eq!(digests, hasher.hash_bytes(b"test file content"));

        assert!(matches!(hasher.hash_file(dir.path()), Err(Error::NotAFile)));
        assert!(matches!(
            hasher.hash_file(&dir.path().join("missing")),
            Err(Error::Io(_))
        ));
    }
}
