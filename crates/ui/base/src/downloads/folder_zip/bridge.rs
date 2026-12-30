//! Bounded async-source to blocking ZIP writer handshake. The source must
//! provide verified per-file EOF and a positive final verification. Neither
//! closing a channel nor cancelling a task can manufacture either marker.

use std::future::Future;
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep, sleep_until};

use super::super::BulkDestination;
use super::{FolderZipEntry, FolderZipKind, FolderZipPlan, ZipPublicationCheck, write_folder_zip};

const FRAME_BYTES: usize = 64 * 1024;
const FRAME_QUEUE: usize = 2;
const MAX_SOURCE_CHUNK: usize = 1024 * 1024;
const CANCEL_INTERVAL: Duration = Duration::from_millis(25);

/// A source is owned by the async task, never sent to the blocking writer.
/// Returning None means exact EOF and successful source post-verification;
/// final verification must freshly check the original complete plan.
pub trait FolderZipSource: Send {
    type Error: Send;

    fn open(
        &mut self,
        entry: &FolderZipEntry,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
    fn next_chunk(&mut self) -> impl Future<Output = Result<Option<Vec<u8>>, Self::Error>> + Send;
    fn verify_final(
        &mut self,
    ) -> impl Future<Output = Result<ZipPublicationCheck, Self::Error>> + Send;
    /// This must continue to be true after final verification, until the
    /// operation's original context expires or becomes invalid.
    fn is_current(&self) -> bool;
}

#[derive(Debug)]
pub enum FolderZipBridgeError<E> {
    Source(E),
    Local(io::Error),
    Cancelled,
    TimedOut,
    Protocol,
    Worker,
}

enum Frame {
    Bytes(Vec<u8>),
    EndVerified,
}

enum Request {
    Open {
        entry: FolderZipEntry,
        frames: mpsc::Sender<Frame>,
    },
    Verify {
        verified: oneshot::Sender<ZipPublicationCheck>,
    },
}

fn protocol_io() -> io::Error {
    io::Error::other("folder archive verification channel closed")
}

struct VerifiedReader {
    frames: mpsc::Receiver<Frame>,
    pending: Vec<u8>,
    offset: usize,
    ended: bool,
    cancelled: Arc<AtomicBool>,
}

impl Read for VerifiedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "folder archive cancelled",
            ));
        }
        if buf.is_empty() || self.ended {
            return Ok(0);
        }
        if self.offset == self.pending.len() {
            match self.frames.blocking_recv().ok_or_else(protocol_io)? {
                Frame::Bytes(bytes) if !bytes.is_empty() && bytes.len() <= FRAME_BYTES => {
                    self.pending = bytes;
                    self.offset = 0;
                }
                Frame::EndVerified => {
                    if self.cancelled.load(Ordering::Acquire) {
                        return Err(io::Error::new(
                            io::ErrorKind::Interrupted,
                            "folder archive cancelled",
                        ));
                    }
                    self.ended = true;
                    return Ok(0);
                }
                _ => return Err(protocol_io()),
            }
        }
        if self.cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "folder archive cancelled",
            ));
        }
        let count = buf.len().min(self.pending.len() - self.offset);
        buf[..count].copy_from_slice(&self.pending[self.offset..self.offset + count]);
        self.offset += count;
        Ok(count)
    }
}

struct CancelOnDrop(Arc<AtomicBool>, bool);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.1 {
            self.0.store(true, Ordering::Release);
        }
    }
}

fn current<S: FolderZipSource>(
    source: &S,
    cancelled: &AtomicBool,
) -> Result<(), FolderZipBridgeError<S::Error>> {
    if cancelled.load(Ordering::Acquire) || !source.is_current() {
        Err(FolderZipBridgeError::Cancelled)
    } else {
        Ok(())
    }
}

async fn pump<S: FolderZipSource>(
    source: &mut S,
    expected: &[FolderZipEntry],
    total: u64,
    mut requests: mpsc::Receiver<Request>,
    cancelled: &AtomicBool,
    deadline: Instant,
    progress: &mut (impl FnMut(u64, u64) + Send),
) -> Result<(), FolderZipBridgeError<S::Error>> {
    let mut next = 0usize;
    let mut transferred = 0u64;
    while let Some(request) = requests.recv().await {
        current(source, cancelled)?;
        match request {
            Request::Open { entry, frames } => {
                let item = expected.get(next).ok_or(FolderZipBridgeError::Protocol)?;
                if entry.id != item.id
                    || entry.components != item.components
                    || entry.kind != item.kind
                {
                    return Err(FolderZipBridgeError::Protocol);
                }
                let FolderZipKind::File { size } = item.kind else {
                    return Err(FolderZipBridgeError::Protocol);
                };
                tokio::select! {
                    biased;
                    _ = frames.closed() => return Err(FolderZipBridgeError::Protocol),
                    result = source.open(item) => result.map_err(FolderZipBridgeError::Source)?,
                }
                current(source, cancelled)?;
                let mut remaining = size;
                loop {
                    // Only the owning source can establish the verified EOF.
                    let bytes = tokio::select! {
                        biased;
                        _ = frames.closed() => return Err(FolderZipBridgeError::Protocol),
                        result = source.next_chunk() => result.map_err(FolderZipBridgeError::Source)?,
                    };
                    current(source, cancelled)?;
                    match bytes {
                        Some(bytes) => {
                            if bytes.is_empty()
                                || bytes.len() > MAX_SOURCE_CHUNK
                                || bytes.len() as u64 > remaining
                            {
                                return Err(FolderZipBridgeError::Protocol);
                            }
                            for chunk in bytes.chunks(FRAME_BYTES) {
                                current(source, cancelled)?;
                                frames
                                    .send(Frame::Bytes(chunk.to_vec()))
                                    .await
                                    .map_err(|_| FolderZipBridgeError::Protocol)?;
                                current(source, cancelled)?;
                                remaining -= chunk.len() as u64;
                                transferred = transferred
                                    .checked_add(chunk.len() as u64)
                                    .filter(|n| *n <= total)
                                    .ok_or(FolderZipBridgeError::Protocol)?;
                                progress(transferred, total);
                            }
                        }
                        None if remaining == 0 => {
                            frames
                                .send(Frame::EndVerified)
                                .await
                                .map_err(|_| FolderZipBridgeError::Protocol)?;
                            break;
                        }
                        None => return Err(FolderZipBridgeError::Protocol),
                    }
                }
                next += 1;
            }
            Request::Verify { mut verified } => {
                if next != expected.len() || transferred != total {
                    return Err(FolderZipBridgeError::Protocol);
                }
                let check = tokio::select! {
                    biased;
                    _ = verified.closed() => return Err(FolderZipBridgeError::Protocol),
                    result = source.verify_final() => result.map_err(FolderZipBridgeError::Source)?,
                };
                current(source, cancelled)?;
                let guarded: ZipPublicationCheck = Box::new(move || {
                    Instant::now() < deadline && check() && Instant::now() < deadline
                });
                if !guarded() {
                    return Err(FolderZipBridgeError::Cancelled);
                }
                verified
                    .send(guarded)
                    .map_err(|_| FolderZipBridgeError::Protocol)?;
                return Ok(());
            }
        }
    }
    Err(FolderZipBridgeError::Protocol)
}

async fn wait_cancelled(cancelled: &AtomicBool) {
    loop {
        if cancelled.load(Ordering::Acquire) {
            return;
        }
        sleep(CANCEL_INTERVAL).await;
    }
}

/// Call on a Tokio runtime. Only the local ZIP writer runs on a blocking
/// worker. The caller retains its original source/session in the async pump;
/// the data channel is bounded to two 64KiB frames plus the current bounded
/// source chunk. Cancellation or timeout drops the sender and request receiver
/// to wake the writer, then awaits its real result. If local publication wins
/// the last cooperative cancellation race, return the actual saved path.
pub async fn download_folder_zip<S: FolderZipSource>(
    plan: FolderZipPlan,
    target: PathBuf,
    destination: BulkDestination,
    cancelled: Arc<AtomicBool>,
    deadline: Instant,
    source: S,
    progress: impl FnMut(u64, u64) + Send,
) -> Result<PathBuf, FolderZipBridgeError<S::Error>> {
    download_folder_zip_with_stopping(
        plan,
        target,
        destination,
        cancelled,
        deadline,
        source,
        progress,
        || {},
    )
    .await
}

/// Report that the source has stopped and the local writer must settle.
/// The callback is a non-terminal notification; the worker and its actual
/// publication result remain authoritative even if a filesystem call blocks.
pub async fn download_folder_zip_with_stopping<S: FolderZipSource>(
    plan: FolderZipPlan,
    target: PathBuf,
    destination: BulkDestination,
    cancelled: Arc<AtomicBool>,
    deadline: Instant,
    mut source: S,
    mut progress: impl FnMut(u64, u64) + Send,
    mut on_stopping: impl FnMut() + Send,
) -> Result<PathBuf, FolderZipBridgeError<S::Error>> {
    current(&source, &cancelled)?;
    if Instant::now() >= deadline {
        return Err(FolderZipBridgeError::TimedOut);
    }
    let mut guard = CancelOnDrop(cancelled.clone(), true);
    let expected: Vec<_> = plan
        .entries
        .iter()
        .filter(|e| matches!(e.kind, FolderZipKind::File { .. }))
        .cloned()
        .collect();
    let total = plan.total_file_bytes();
    let (request_tx, request_rx) = mpsc::channel::<Request>(1);
    let worker_cancel = cancelled.clone();
    let mut worker = tokio::task::spawn_blocking(move || {
        write_folder_zip(
            &plan,
            &target,
            destination,
            &worker_cancel,
            |entry| {
                let (frames, receiver) = mpsc::channel(FRAME_QUEUE);
                request_tx
                    .blocking_send(Request::Open {
                        entry: entry.clone(),
                        frames,
                    })
                    .map_err(|_| protocol_io())?;
                Ok(VerifiedReader {
                    frames: receiver,
                    pending: Vec::new(),
                    offset: 0,
                    ended: false,
                    cancelled: worker_cancel.clone(),
                })
            },
            || {
                let (verified, receipt) = oneshot::channel();
                request_tx
                    .blocking_send(Request::Verify { verified })
                    .map_err(|_| protocol_io())?;
                receipt.blocking_recv().map_err(|_| protocol_io())
            },
        )
    });
    let outcome = tokio::select! {
        biased;
        _ = wait_cancelled(&cancelled) => Err(FolderZipBridgeError::Cancelled),
        _ = sleep_until(deadline) => Err(FolderZipBridgeError::TimedOut),
        result = pump(&mut source, &expected, total, request_rx, &cancelled, deadline, &mut progress) => result,
    };
    let already_stopping = outcome.is_err();
    if already_stopping {
        cancelled.store(true, Ordering::Release);
        on_stopping();
    }
    // A successful graph gate is not proof of local publication. Also
    // keep the deadline active while the local no-clobber claim settles.
    let (joined, late_stop) = tokio::select! {
        biased;
        result = &mut worker => (result, None),
        _ = sleep_until(deadline) => {
            cancelled.store(true, Ordering::Release);
            if !already_stopping {
                on_stopping();
            }
            (worker.await, Some(FolderZipBridgeError::TimedOut))
        }
        _ = wait_cancelled(&cancelled) => {
            if !already_stopping {
                on_stopping();
            }
            (worker.await, Some(FolderZipBridgeError::Cancelled))
        }
    };
    guard.1 = false;
    match joined {
        Ok(Ok(path)) => Ok(path),
        Ok(Err(local)) => match outcome {
            Err(FolderZipBridgeError::Source(error)) => Err(FolderZipBridgeError::Source(error)),
            Err(FolderZipBridgeError::Cancelled) => Err(FolderZipBridgeError::Cancelled),
            Err(FolderZipBridgeError::TimedOut) => Err(FolderZipBridgeError::TimedOut),
            Ok(()) => {
                if let Some(reason) = late_stop {
                    Err(reason)
                } else if Instant::now() >= deadline {
                    Err(FolderZipBridgeError::TimedOut)
                } else if cancelled.load(Ordering::Acquire)
                    || local.kind() == io::ErrorKind::Interrupted
                {
                    Err(FolderZipBridgeError::Cancelled)
                } else {
                    Err(FolderZipBridgeError::Local(local))
                }
            }
            _ => Err(FolderZipBridgeError::Local(local)),
        },
        Err(_) => Err(FolderZipBridgeError::Worker),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::VecDeque, fs};
    use zip::ZipArchive;

    struct Source {
        chunks: VecDeque<Result<Option<Vec<u8>>, &'static str>>,
        opened: Vec<String>,
        final_ok: bool,
        verified: bool,
        current: bool,
    }

    impl FolderZipSource for Source {
        type Error = &'static str;
        async fn open(&mut self, entry: &FolderZipEntry) -> Result<(), Self::Error> {
            self.opened.push(entry.id.clone());
            Ok(())
        }
        async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, Self::Error> {
            self.chunks.pop_front().unwrap_or(Err("unexpected read"))
        }
        async fn verify_final(&mut self) -> Result<ZipPublicationCheck, Self::Error> {
            if !self.final_ok || !self.chunks.is_empty() {
                return Err("final verification failed");
            }
            self.verified = true;
            Ok(Box::new(|| true))
        }
        fn is_current(&self) -> bool {
            self.current
        }
    }

    fn source(chunks: Vec<Result<Option<Vec<u8>>, &'static str>>, final_ok: bool) -> Source {
        Source {
            chunks: chunks.into(),
            opened: Vec::new(),
            final_ok,
            verified: false,
            current: true,
        }
    }

    fn plan(size: Option<u64>) -> FolderZipPlan {
        let mut entries = vec![FolderZipEntry {
            id: "folder".into(),
            components: vec!["Archive".into()],
            kind: FolderZipKind::Folder,
        }];
        if let Some(size) = size {
            entries.push(FolderZipEntry {
                id: "file".into(),
                components: vec!["Archive".into(), "Report.docx".into()],
                kind: FolderZipKind::File { size },
            });
        }
        FolderZipPlan::new(entries).unwrap()
    }

    fn clean(directory: &std::path::Path) {
        assert_eq!(fs::read_dir(directory).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn folder_zip_bridge_exact_bytes_multiple_frames_and_final_gate() {
        let dir = tempfile::tempdir().unwrap();
        let data = vec![b'x'; 3 * FRAME_BYTES + 3];
        let mut progress = Vec::new();
        let result = download_folder_zip(
            plan(Some(data.len() as u64)),
            dir.path().join("Archive.zip"),
            BulkDestination::confirm(dir.path()).unwrap(),
            Arc::new(AtomicBool::new(false)),
            Instant::now() + Duration::from_secs(5),
            source(vec![Ok(Some(data.clone())), Ok(None)], true),
            |done, total| progress.push((done, total)),
        )
        .await
        .unwrap();
        assert_eq!(
            progress.last(),
            Some(&(data.len() as u64, data.len() as u64))
        );
        let mut zip = ZipArchive::new(fs::File::open(result).unwrap()).unwrap();
        let mut read = Vec::new();
        zip.by_name("Archive/Report.docx")
            .unwrap()
            .read_to_end(&mut read)
            .unwrap();
        assert_eq!(read, data);
    }

    #[tokio::test]
    async fn folder_zip_bridge_verified_empty_folder_and_zero_file() {
        for size in [None, Some(0)] {
            let dir = tempfile::tempdir().unwrap();
            let chunks = if size.is_some() {
                vec![Ok(None)]
            } else {
                vec![]
            };
            let path = download_folder_zip(
                plan(size),
                dir.path().join("Archive.zip"),
                BulkDestination::confirm(dir.path()).unwrap(),
                Arc::new(AtomicBool::new(false)),
                Instant::now() + Duration::from_secs(5),
                source(chunks, true),
                |_, _| {},
            )
            .await
            .unwrap();
            let mut zip = ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
            assert!(zip.by_name("Archive/").unwrap().is_dir());
            if size.is_some() {
                assert_eq!(zip.by_name("Archive/Report.docx").unwrap().size(), 0);
            }
        }
    }

    #[tokio::test]
    async fn folder_zip_bridge_rejects_exact_bytes_without_verified_eof_or_final_gate() {
        for (size, chunks, final_ok) in [
            (
                Some(3),
                vec![Ok(Some(b"abc".to_vec())), Err("post-check failed")],
                true,
            ),
            (Some(3), vec![Ok(Some(b"abc".to_vec())), Ok(None)], false),
            (Some(3), vec![Ok(Some(b"ab".to_vec())), Ok(None)], true),
            (Some(3), vec![Ok(Some(b"abcd".to_vec())), Ok(None)], true),
            (None, vec![], false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let result = download_folder_zip(
                plan(size),
                dir.path().join("Archive.zip"),
                BulkDestination::confirm(dir.path()).unwrap(),
                Arc::new(AtomicBool::new(false)),
                Instant::now() + Duration::from_secs(5),
                source(chunks, final_ok),
                |_, _| {},
            )
            .await;
            assert!(result.is_err());
            clean(dir.path());
        }
    }

    struct PendingSource;
    impl FolderZipSource for PendingSource {
        type Error = &'static str;
        async fn open(&mut self, _: &FolderZipEntry) -> Result<(), Self::Error> {
            Ok(())
        }
        async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, Self::Error> {
            std::future::pending().await
        }
        async fn verify_final(&mut self) -> Result<ZipPublicationCheck, Self::Error> {
            Err("must not verify")
        }
        fn is_current(&self) -> bool {
            true
        }
    }

    #[tokio::test]
    async fn folder_zip_bridge_deadline_and_cancellation_wake_blocking_reader() {
        for cancel_first in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let cancelled = Arc::new(AtomicBool::new(false));
            let signal = cancelled.clone();
            let cancel_task = tokio::spawn(async move {
                if cancel_first {
                    sleep(Duration::from_millis(50)).await;
                    signal.store(true, Ordering::Release);
                }
            });
            let deadline = Instant::now()
                + if cancel_first {
                    Duration::from_secs(5)
                } else {
                    Duration::from_millis(100)
                };
            let result = tokio::time::timeout(
                Duration::from_secs(5),
                download_folder_zip(
                    plan(Some(3)),
                    dir.path().join("Archive.zip"),
                    BulkDestination::confirm(dir.path()).unwrap(),
                    cancelled,
                    deadline,
                    PendingSource,
                    |_, _| {},
                ),
            )
            .await
            .unwrap();
            if cancel_first {
                assert!(matches!(result, Err(FolderZipBridgeError::Cancelled)));
            } else {
                assert!(matches!(result, Err(FolderZipBridgeError::TimedOut)));
            }
            cancel_task.await.unwrap();
            clean(dir.path());
        }
    }

    struct SlowGate;
    impl FolderZipSource for SlowGate {
        type Error = &'static str;
        async fn open(&mut self, _: &FolderZipEntry) -> Result<(), Self::Error> {
            Err("empty")
        }
        async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, Self::Error> {
            Err("empty")
        }
        async fn verify_final(&mut self) -> Result<ZipPublicationCheck, Self::Error> {
            let count = std::sync::atomic::AtomicUsize::new(0);
            Ok(Box::new(move || {
                if count.fetch_add(1, Ordering::AcqRel) == 0 {
                    return true;
                }
                // Synthetic only: suspend the blocking publisher after the
                // positive gate so the owning task observes its deadline.
                std::thread::sleep(Duration::from_millis(250));
                false
            }))
        }
        fn is_current(&self) -> bool {
            true
        }
    }

    #[tokio::test]
    async fn folder_zip_bridge_late_publication_timeout_is_typed() {
        let dir = tempfile::tempdir().unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            download_folder_zip(
                plan(None),
                dir.path().join("Archive.zip"),
                BulkDestination::confirm(dir.path()).unwrap(),
                Arc::new(AtomicBool::new(false)),
                Instant::now() + Duration::from_millis(100),
                SlowGate,
                |_, _| {},
            ),
        )
        .await
        .unwrap();
        assert!(matches!(result, Err(FolderZipBridgeError::TimedOut)));
        clean(dir.path());
    }

    struct ParkedGate {
        entered: Option<oneshot::Sender<()>>,
        release: Option<std::sync::mpsc::Receiver<()>>,
    }
    impl FolderZipSource for ParkedGate {
        type Error = &'static str;
        async fn open(&mut self, _: &FolderZipEntry) -> Result<(), Self::Error> {
            Err("empty")
        }
        async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, Self::Error> {
            Err("empty")
        }
        async fn verify_final(&mut self) -> Result<ZipPublicationCheck, Self::Error> {
            let entered = std::sync::Mutex::new(self.entered.take());
            let release = std::sync::Mutex::new(self.release.take());
            let count = std::sync::atomic::AtomicUsize::new(0);
            Ok(Box::new(move || {
                if count.fetch_add(1, Ordering::AcqRel) == 1 {
                    if let Some(entered) = entered.lock().unwrap().take() {
                        let _ = entered.send(());
                    }
                    if let Some(release) = release.lock().unwrap().take() {
                        return release.recv_timeout(Duration::from_secs(8)).is_ok();
                    }
                }
                true
            }))
        }
        fn is_current(&self) -> bool {
            true
        }
    }

    #[tokio::test]
    async fn folder_zip_bridge_reports_stopping_before_real_worker_settles() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Archive.zip");
        let destination = BulkDestination::confirm(dir.path()).unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (stopping_tx, mut stopping_rx) = mpsc::unbounded_channel();
        let semaphore = Arc::new(tokio::sync::Semaphore::new(1));
        let permit = semaphore.clone().try_acquire_owned().unwrap();
        let cancel_for_job = cancelled.clone();
        let target_for_job = target.clone();
        let job = tokio::spawn(async move {
            let _permit = permit;
            download_folder_zip_with_stopping(
                plan(None),
                target_for_job,
                destination,
                cancel_for_job,
                Instant::now() + Duration::from_secs(10),
                ParkedGate {
                    entered: Some(entered_tx),
                    release: Some(release_rx),
                },
                |_, _| {},
                || {
                    let _ = stopping_tx.send(());
                },
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(3), entered_rx)
            .await
            .unwrap()
            .unwrap();
        cancelled.store(true, Ordering::Release);
        tokio::time::timeout(Duration::from_secs(3), stopping_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(!job.is_finished());
        assert!(semaphore.clone().try_acquire_owned().is_err());
        assert!(!target.exists());
        release_tx.send(()).unwrap();
        let outcome = tokio::time::timeout(Duration::from_secs(5), job)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(outcome, Err(FolderZipBridgeError::Cancelled)));
        assert!(stopping_rx.recv().await.is_none());
        assert!(semaphore.try_acquire_owned().is_ok());
        clean(dir.path());
    }

    #[test]
    fn folder_zip_bridge_channel_close_is_not_eof() {
        let (sender, receiver) = mpsc::channel(FRAME_QUEUE);
        drop(sender);
        let mut reader = VerifiedReader {
            frames: receiver,
            pending: Vec::new(),
            offset: 0,
            ended: false,
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        assert!(reader.read(&mut [0u8; 1]).is_err());
    }
}
