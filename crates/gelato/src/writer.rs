//! Writes extracted files on worker threads.
//!
//! Formats that decompress as one stream (7z, cabinets) produce files one after another on a
//! single thread. On Windows, creating and closing a file costs far more than writing it (the
//! virus scanner looks at every file when it is closed), so for archives of thousands of small
//! files that thread would mostly wait. It hands the files to these workers instead and goes
//! on decompressing.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{Read, Write as _};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};

use anyhow::{Context, Result, anyhow};

/// Bytes waiting to be written, at most; the decompressing thread waits beyond it.
const BUDGET: usize = 128 << 20;
/// Files larger than this are written by the decompressing thread as they are read, so no
/// big file sits in memory.
const INLINE: u64 = 8 << 20;
const WORKERS: usize = 6;

pub struct Writers {
    queue: Mutex<Queue>,
    work: Condvar,
    space: Condvar,
    written: AtomicU64,
}

#[derive(Default)]
struct Queue {
    files: VecDeque<(PathBuf, Vec<u8>)>,
    bytes: usize,
    active: usize,
    closed: bool,
    error: Option<anyhow::Error>,
}

/// Tells the workers nothing more is coming, also when the producer panics: otherwise they
/// would wait forever, and the scope with them.
struct Close<'a>(&'a Writers);

impl Drop for Close<'_> {
    fn drop(&mut self) {
        self.0.lock().closed = true;
        self.0.work.notify_all();
    }
}

/// Runs `produce` with a pool of writers; returns once every file is written. The first error,
/// the producer's or a writer's, wins.
pub fn with_writers<T>(produce: impl FnOnce(&Writers) -> Result<T>) -> Result<T> {
    let writers = Writers {
        queue: Mutex::new(Queue::default()),
        work: Condvar::new(),
        space: Condvar::new(),
        written: AtomicU64::new(0),
    };
    let produced = std::thread::scope(|scope| {
        for _ in 0..WORKERS {
            scope.spawn(|| writers.work());
        }
        let _close = Close(&writers);
        produce(&writers)
    });
    let error = writers.lock().error.take();
    match (produced, error) {
        (Err(err), _) | (Ok(_), Some(err)) => Err(err),
        (Ok(value), None) => Ok(value),
    }
}

impl Writers {
    fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many files have been written so far.
    pub fn written(&self) -> u64 {
        self.written.load(Ordering::Relaxed)
    }

    /// Fails if a writer has failed, so the producer stops early.
    pub fn check(&self) -> Result<()> {
        match &self.lock().error {
            Some(err) => Err(anyhow!("{err:#}")),
            None => Ok(()),
        }
    }

    /// Waits until every queued file has been written, or a writer has failed.
    pub fn flush(&self) -> Result<()> {
        let mut queue = self.lock();
        while queue.error.is_none() && (!queue.files.is_empty() || queue.active > 0) {
            queue = self
                .space
                .wait(queue)
                .unwrap_or_else(PoisonError::into_inner);
        }
        match &queue.error {
            Some(err) => Err(anyhow!("{err:#}")),
            None => Ok(()),
        }
    }

    /// Writes `size` bytes from `data` to `path`: queued for a worker, or here if it is big.
    pub fn write_from(&self, path: PathBuf, size: u64, data: &mut dyn Read) -> Result<()> {
        if size > INLINE {
            let mut file =
                File::create(&path).with_context(|| format!("can't create {}", path.display()))?;
            std::io::copy(data, &mut file)
                .with_context(|| format!("can't write {}", path.display()))?;
            self.written.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
        data.read_to_end(&mut bytes)?;
        self.write(path, bytes)
    }

    /// Queues `bytes` to be written to `path`, waiting while too much is queued.
    pub fn write(&self, path: PathBuf, bytes: Vec<u8>) -> Result<()> {
        let mut queue = self.lock();
        while queue.bytes > 0 && queue.bytes + bytes.len() > BUDGET && queue.error.is_none() {
            queue = self
                .space
                .wait(queue)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if let Some(err) = &queue.error {
            return Err(anyhow!("{err:#}"));
        }
        queue.bytes += bytes.len();
        queue.files.push_back((path, bytes));
        drop(queue);
        self.work.notify_one();
        Ok(())
    }

    fn work(&self) {
        loop {
            let mut queue = self.lock();
            let (path, bytes) = loop {
                if queue.error.is_some() {
                    return;
                }
                if let Some(job) = queue.files.pop_front() {
                    queue.active += 1;
                    break job;
                }
                if queue.closed {
                    return;
                }
                queue = self
                    .work
                    .wait(queue)
                    .unwrap_or_else(PoisonError::into_inner);
            };
            drop(queue);
            let result = File::create(&path)
                .and_then(|mut file| file.write_all(&bytes))
                .with_context(|| format!("can't write {}", path.display()));
            let mut queue = self.lock();
            queue.active -= 1;
            queue.bytes -= bytes.len();
            match result {
                Ok(()) => {
                    self.written.fetch_add(1, Ordering::Relaxed);
                }
                Err(err) => {
                    queue.error.get_or_insert(err);
                    self.work.notify_all();
                }
            }
            drop(queue);
            self.space.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_every_file() {
        let dir = tempfile::tempdir().unwrap();
        let count = with_writers(|w| {
            for i in 0..200 {
                let data = vec![u8::try_from(i % 256).unwrap(); i * 10];
                w.write_from(
                    dir.path().join(format!("{i}.bin")),
                    data.len() as u64,
                    &mut data.as_slice(),
                )?;
            }
            // One big enough to be written inline.
            let big = vec![7u8; usize::try_from(INLINE).unwrap() + 1];
            w.write_from(
                dir.path().join("big.bin"),
                big.len() as u64,
                &mut big.as_slice(),
            )?;
            Ok(())
        })
        .map(|()| std::fs::read_dir(dir.path()).unwrap().count());
        assert_eq!(count.unwrap(), 201);
        assert_eq!(
            std::fs::read(dir.path().join("42.bin")).unwrap(),
            vec![42u8; 420]
        );
    }

    #[test]
    fn flush_waits_for_every_file() {
        let dir = tempfile::tempdir().unwrap();
        with_writers(|w| {
            for i in 0..100 {
                let data = vec![u8::try_from(i % 256).unwrap(); 16];
                w.write_from(
                    dir.path().join(format!("{i}.bin")),
                    data.len() as u64,
                    &mut data.as_slice(),
                )?;
            }
            w.flush()?;
            for i in 0..100 {
                assert!(dir.path().join(format!("{i}.bin")).is_file());
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn a_failed_write_fails_the_whole() {
        let dir = tempfile::tempdir().unwrap();
        let result = with_writers(|w| {
            w.write(dir.path().join("missing").join("a.bin"), vec![1])?;
            Ok(())
        });
        assert!(result.is_err());
    }

    #[test]
    fn flush_reports_a_failed_write() {
        let dir = tempfile::tempdir().unwrap();
        let result = with_writers(|w| {
            w.write(dir.path().join("missing").join("a.bin"), vec![1])?;
            w.flush()
        });
        assert!(result.is_err());
    }
}
