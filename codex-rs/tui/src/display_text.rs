//! Reconstructible display text backed by a private file, independently of model history.
//!
//! The caller supplies an unnamed tempfile on persistent storage, not a RAM-backed temp directory.
//! Committed text is written before its heap allocation is released. A byte- and entry-bounded
//! cache serves nearby renders; old text remains readable without keeping it in anonymous memory.
//! There are no mappings, unsafe lifetime extensions, or changes to the authoritative rollout.

use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::io::Read;
use std::io::Seek;
use std::io::SeekFrom;
use std::io::Write;
use std::ops::Range;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

const CACHE_BYTES: usize = 8 * 1024 * 1024;
const CACHE_ENTRIES: usize = 64;
const PREVIEW_LINES: usize = 8;
static ARCHIVE: OnceLock<Arc<DisplayArchive>> = OnceLock::new();

/// Initialize once per TUI process. The file must be private and owned exclusively by this archive.
/// Closing the process removes the disposable cache; the saved rollout remains authoritative.
pub(crate) fn initialize(file: File, report_error: fn(&io::Error)) {
    let _ = ARCHIVE.set(Arc::new(DisplayArchive::new(file, report_error)));
}

#[derive(Clone)]
pub(crate) struct DisplayText {
    storage: Storage,
    line_count: usize,
    head: Vec<Range<usize>>,
    tail: Vec<Range<usize>>,
    blank: bool,
}

#[derive(Clone)]
enum Storage {
    Memory(Arc<str>),
    Disk {
        archive: Arc<DisplayArchive>,
        offset: u64,
        len: usize,
    },
}

impl std::fmt::Debug for DisplayText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Debugging a cell must not read old text or expose transcript contents.
        f.debug_struct("DisplayText")
            .field("bytes", &self.len())
            .field("lines", &self.line_count)
            .field("disk_backed", &matches!(self.storage, Storage::Disk { .. }))
            .finish()
    }
}

impl Default for DisplayText {
    fn default() -> Self {
        Self::memory(String::new())
    }
}

impl From<String> for DisplayText {
    fn from(text: String) -> Self {
        match ARCHIVE.get() {
            Some(archive) => Self::store(text, Arc::clone(archive)),
            None => Self::memory(text),
        }
    }
}

impl DisplayText {
    fn memory(text: String) -> Self {
        Self {
            line_count: text.lines().count(),
            head: head_ranges(&text),
            tail: tail_ranges(&text),
            blank: text.trim().is_empty(),
            storage: Storage::Memory(Arc::from(text)),
        }
    }

    fn store(text: String, archive: Arc<DisplayArchive>) -> Self {
        // Empty text needs neither a file extent nor a cache entry.
        if text.is_empty() || archive.write_failed.load(Ordering::Relaxed) {
            return Self::memory(text);
        }
        let len = text.len();
        let line_count = text.lines().count();
        let head = head_ranges(&text);
        let tail = tail_ranges(&text);
        let blank = text.trim().is_empty();
        let result = (|| {
            let mut file = archive
                .file
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let offset = file.seek(SeekFrom::End(0))?;
            file.write_all(text.as_bytes())?;
            Ok::<_, io::Error>(offset)
        })();
        match result {
            Ok(offset) => {
                // Cache only text which fits the budget. A huge output is released immediately.
                if len <= CACHE_BYTES {
                    archive.cache_insert(offset, Arc::from(text));
                }
                Self {
                    storage: Storage::Disk {
                        archive,
                        offset,
                        len,
                    },
                    line_count,
                    head,
                    tail,
                    blank,
                }
            }
            Err(error) => {
                // Failed writes must never discard text. Stop retrying a full/broken disk for
                // every subsequent notification, and report the fallback once.
                if !archive.write_failed.swap(true, Ordering::Relaxed) {
                    (archive.report_error)(&error);
                }
                Self::memory(text)
            }
        }
    }

    pub(crate) fn len(&self) -> usize {
        match &self.storage {
            Storage::Memory(text) => text.len(),
            Storage::Disk { len, .. } => *len,
        }
    }

    pub(crate) fn line_count(&self) -> usize {
        self.line_count
    }

    pub(crate) fn is_blank(&self) -> bool {
        self.blank
    }

    /// Bounded reads for collapsed activity rows. Full source stays available through `read`.
    pub(crate) fn preview_tail_lines(&self, limit: usize, max_line_bytes: usize) -> Vec<String> {
        let start = self.tail.len().saturating_sub(limit);
        self.preview(&self.tail[start..], max_line_bytes)
    }

    pub(crate) fn preview_head_lines(&self, limit: usize, max_line_bytes: usize) -> Vec<String> {
        self.preview(&self.head[..self.head.len().min(limit)], max_line_bytes)
    }

    fn preview(&self, ranges: &[Range<usize>], max_line_bytes: usize) -> Vec<String> {
        ranges
            .iter()
            .map(|range| {
                let len = range.len().min(max_line_bytes);
                let bytes = match &self.storage {
                    Storage::Memory(text) => {
                        Ok(text.as_bytes()[range.start..range.start + len].to_vec())
                    }
                    Storage::Disk {
                        archive, offset, ..
                    } => archive.read_bytes(*offset + range.start as u64, len),
                };
                match bytes {
                    Ok(mut bytes) => {
                        // A byte limit may end inside the last UTF-8 character. Never split it.
                        if let Err(error) = std::str::from_utf8(&bytes) {
                            if error.error_len().is_some() || len == range.len() {
                                return self
                                    .read_error(&io::Error::new(io::ErrorKind::InvalidData, error))
                                    .to_string();
                            }
                            bytes.truncate(error.valid_up_to());
                        }
                        let mut text = String::from_utf8(bytes).expect("validated UTF-8 preview");
                        if len < range.len() {
                            text.push('…');
                        }
                        text
                    }
                    Err(error) => self.read_error(&error).to_string(),
                }
            })
            .collect()
    }

    pub(crate) fn read(&self) -> Arc<str> {
        match self.try_read() {
            Ok(text) => text,
            Err(error) => self.read_error(&error),
        }
    }

    fn read_error(&self, error: &io::Error) -> Arc<str> {
        if let Storage::Disk { archive, .. } = &self.storage {
            if !archive.read_failed.swap(true, Ordering::Relaxed) {
                (archive.report_error)(&error);
            }
        }
        // A cache read failure is visible, not a silently shortened conversation.
        Arc::from(format!(
            "[Display history could not be read: {error}. The saved session is unchanged.]"
        ))
    }

    fn try_read(&self) -> io::Result<Arc<str>> {
        match &self.storage {
            Storage::Memory(text) => Ok(Arc::clone(text)),
            Storage::Disk {
                archive,
                offset,
                len,
            } => archive.read(*offset, *len),
        }
    }

    pub(crate) fn lines(&self) -> DisplayLines {
        let text = self.read();
        let end = text.len();
        DisplayLines {
            text,
            start: 0,
            end,
        }
    }
}

fn head_ranges(text: &str) -> Vec<Range<usize>> {
    let mut start = 0;
    text.lines()
        .take(PREVIEW_LINES)
        .map(|line| {
            let range = start..start + line.len();
            start += line.len();
            if text.as_bytes().get(start) == Some(&b'\r') {
                start += 1;
            }
            if text.as_bytes().get(start) == Some(&b'\n') {
                start += 1;
            }
            range
        })
        .collect()
}

fn tail_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut end = text.len();
    while end > 0 && ranges.len() < PREVIEW_LINES {
        let terminated = text.as_bytes()[end - 1] == b'\n';
        let line_end = end - usize::from(terminated);
        let start = text[..line_end].rfind('\n').map_or(0, |index| index + 1);
        let content_end = line_end - usize::from(terminated && text[..line_end].ends_with('\r'));
        ranges.push(start..content_end);
        end = start;
    }
    ranges.reverse();
    ranges
}

/// Owning iterator: a render can outlive a cache eviction without borrowing a locked cache.
/// Only the requested lines are copied; in particular, tail previews need not allocate every line.
pub(crate) struct DisplayLines {
    text: Arc<str>,
    start: usize,
    end: usize,
}

impl Iterator for DisplayLines {
    type Item = String;

    fn next(&mut self) -> Option<Self::Item> {
        if self.start == self.end {
            return None;
        }
        let rest = &self.text[self.start..self.end];
        let (len, terminated) = rest
            .find('\n')
            .map_or((rest.len(), false), |len| (len, true));
        let line = &rest[..len];
        let line = if terminated {
            line.strip_suffix('\r').unwrap_or(line)
        } else {
            line
        };
        self.start += len + usize::from(terminated);
        Some(line.to_owned())
    }
}

impl DoubleEndedIterator for DisplayLines {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.start == self.end {
            return None;
        }
        let terminated = self.text.as_bytes()[self.end - 1] == b'\n';
        let end = self.end - usize::from(terminated);
        let start = self.text[self.start..end]
            .rfind('\n')
            .map_or(self.start, |index| self.start + index + 1);
        let line = &self.text[start..end];
        let line = if terminated {
            line.strip_suffix('\r').unwrap_or(line)
        } else {
            line
        };
        self.end = start;
        Some(line.to_owned())
    }
}

struct DisplayArchive {
    file: Mutex<File>,
    cache: Mutex<TextCache>,
    write_failed: AtomicBool,
    read_failed: AtomicBool,
    report_error: fn(&io::Error),
}

#[derive(Default)]
struct TextCache {
    entries: VecDeque<(u64, Arc<str>)>,
    bytes: usize,
}

impl DisplayArchive {
    fn new(file: File, report_error: fn(&io::Error)) -> Self {
        Self {
            file: Mutex::new(file),
            cache: Mutex::new(TextCache::default()),
            write_failed: AtomicBool::new(false),
            read_failed: AtomicBool::new(false),
            report_error,
        }
    }

    fn cache_insert(&self, offset: u64, text: Arc<str>) {
        if text.len() > CACHE_BYTES {
            return;
        }
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(index) = cache.entries.iter().position(|(key, _)| *key == offset) {
            if let Some((_, previous)) = cache.entries.remove(index) {
                cache.bytes -= previous.len();
            }
        }
        while cache.entries.len() >= CACHE_ENTRIES || cache.bytes + text.len() > CACHE_BYTES {
            let Some((_, previous)) = cache.entries.pop_front() else {
                break;
            };
            cache.bytes -= previous.len();
        }
        cache.bytes += text.len();
        cache.entries.push_back((offset, text));
    }

    fn read(&self, offset: u64, len: usize) -> io::Result<Arc<str>> {
        {
            let mut cache = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(index) = cache.entries.iter().position(|(key, _)| *key == offset)
                && let Some(entry) = cache.entries.remove(index)
            {
                let text = Arc::clone(&entry.1);
                cache.entries.push_back(entry);
                return Ok(text);
            }
        }
        let bytes = self.read_bytes(offset, len)?;
        let text: Arc<str> = Arc::from(
            String::from_utf8(bytes)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?,
        );
        self.cache_insert(offset, Arc::clone(&text));
        Ok(text)
    }

    fn read_bytes(&self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        let mut bytes = vec![0; len];
        let mut file = self
            .file
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut bytes)?;
        Ok(bytes)
    }
}
