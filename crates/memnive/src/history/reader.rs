//! Native file broker. Raw records are projected in a file-scoped bounded Wasm store.
use super::{
    Projection,
    chunks::{self, Keys},
    parser::{HistoryParser, HistorySession, ParseError},
};
use crate::platform::capture_since::{CaptureAgent, CaptureSnapshot};
use chrono::{DateTime, FixedOffset};
use hmac::{Hmac, KeyInit, Mac};
use ruzstd::decoding::{
    BlockDecodingStrategy, FrameDecoder,
    errors::{FrameDecoderError, ReadFrameHeaderError},
};
use serde_json::{Value, json};
use sha2::Sha256;
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    error::Error,
    fs::{self, File, Metadata},
    io::{BufRead, BufReader, Read, Seek},
    ops::ControlFlow::{self, Break, Continue},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

#[path = "agy.rs"]
pub(super) mod agy;

#[path = "claude.rs"]
mod claude;

pub(super) const MAX_EXPANDED_BYTES: u64 = 128 * 1024 * 1024;
const MAX_PROJECTED_BYTES: usize = 48 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 32 * 1024 * 1024;
const MAX_ZSTD_WINDOW: usize = 8 * 1024 * 1024;
const MAX_DISCOVERY_BYTES: usize = 16 * 1024 * 1024;
const MAX_DISCOVERY_ENTRIES: usize = 100_000;
const MAX_DISCOVERY_DEPTH: usize = 64;
const PREFETCH_BYTES: usize = 256 * 1024 * 1024;
// Reserve the worst case before scheduling, through replay. Expanded input is
// streamed. Later jobs cannot consume the first job's reservation and stall it.
pub(super) const READ_AHEAD_FILES: usize = (PREFETCH_BYTES - MAX_DISCOVERY_BYTES)
    / (MAX_PROJECTED_BYTES + MAX_OUTPUT_BYTES + MAX_ZSTD_WINDOW);
const _: () = assert!(READ_AHEAD_FILES > 0);

struct Budget(usize);

impl Budget {
    fn charge(&mut self, bytes: usize) -> Result<()> {
        self.0 = self
            .0
            .checked_sub(bytes)
            .ok_or_else(|| fail("CONVERSATION_TOO_LARGE"))?;
        Ok(())
    }

    // Store compact rows instead of retaining a preserve_order map per object.
    // Reserve space for Vec growth and allocation metadata as well as the row.
    fn output(&mut self, message: &Value) -> Result<Box<[u8]>> {
        let row = serde_json::to_vec(message).map_err(|_| fail("READER_FAILED"))?;
        self.charge(row.len() + 2 * size_of::<Box<[u8]>>() + 16)?;
        Ok(row.into_boxed_slice())
    }
}

pub(crate) type Result<T> = std::result::Result<T, String>;
pub(crate) struct Input {
    pub agent: CaptureAgent,
    pub root: PathBuf,
    pub now: i64,
    pub keys: Keys,
    pub capture: CaptureSnapshot,
}
fn fail(reason: &str) -> String {
    reason.into()
}
fn project_line(
    parser: &mut HistorySession<'_>,
    line: Option<&[u8]>,
) -> Result<Option<Projection>> {
    let Some(line) = line.filter(|line| !line.is_empty()) else {
        return Ok(None);
    };
    match parser.parse(line) {
        Ok(projection) => Ok(Some(projection)),
        Err(ParseError::Record) => Ok(None),
        Err(ParseError::Parser) => Err(fail("READER_FAILED")),
    }
}
fn io(error: &std::io::Error) -> String {
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::ELOOP) {
        return fail("SOURCE_UNSAFE");
    }
    if matches!(
        error.kind(),
        std::io::ErrorKind::NotFound
            | std::io::ErrorKind::PermissionDenied
            | std::io::ErrorKind::NotADirectory
    ) {
        fail("SOURCE_MISSING")
    } else {
        fail("READER_FAILED")
    }
}
fn zstd_error(error: &FrameDecoderError) -> String {
    // ruzstd wraps OS read failures as well as errors caused by the frame itself.
    let mut cause = error.source();
    while let Some(error) = cause {
        if let Some(error) = error.downcast_ref::<std::io::Error>()
            && error.raw_os_error().is_some()
        {
            return io(error);
        }
        cause = error.source();
    }
    fail("FILE_INVALID")
}
fn safe(metadata: &Metadata, directory: bool) -> Result<()> {
    if metadata.file_type().is_symlink()
        || if directory {
            !metadata.is_dir()
        } else {
            !metadata.is_file()
        }
    {
        return Err(fail("SOURCE_UNSAFE"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no memory or ownership requirements.
        if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 2 != 0 {
            return Err(fail("SOURCE_UNSAFE"));
        }
    }
    Ok(())
}
#[cfg(unix)]
fn open_beneath(root: &Path, path: &Path) -> Result<File> {
    use std::{
        ffi::CString,
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::fs::OpenOptionsExt,
        },
    };
    let mut directory = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(root)
        .map_err(|error| io(&error))?;
    safe(&directory.metadata().map_err(|error| io(&error))?, true)?;
    let components = path
        .strip_prefix(root)
        .map_err(|_| fail("SOURCE_UNSAFE"))?
        .components()
        .collect::<Vec<_>>();
    for (index, component) in components.iter().enumerate() {
        let std::path::Component::Normal(name) = component else {
            return Err(fail("SOURCE_UNSAFE"));
        };
        use std::os::unix::ffi::OsStrExt;
        let name = CString::new(name.as_bytes()).map_err(|_| fail("SOURCE_UNSAFE"))?;
        let nested = index + 1 < components.len();
        // SAFETY: directory owns a live descriptor and name is NUL-terminated.
        let fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY
                    | libc::O_NOFOLLOW
                    | libc::O_CLOEXEC
                    | if nested { libc::O_DIRECTORY } else { 0 },
            )
        };
        if fd < 0 {
            return Err(io(&std::io::Error::last_os_error()));
        }
        // SAFETY: openat returned a fresh descriptor now owned by this File.
        let file = unsafe { File::from_raw_fd(fd) };
        safe(&file.metadata().map_err(|error| io(&error))?, nested)?;
        directory = file;
    }
    Ok(directory)
}
#[cfg(windows)]
fn history_security(error: &std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => fail("SOURCE_MISSING"),
        _ => fail("SOURCE_UNSAFE"),
    }
}

#[cfg(windows)]
fn open_beneath(root: &Path, path: &Path) -> Result<File> {
    let relative = path.strip_prefix(root).map_err(|_| fail("SOURCE_UNSAFE"))?;
    let mut current = root.to_path_buf();
    crate::platform::verify_history_source_owner(root).map_err(|error| history_security(&error))?;
    for component in relative.components() {
        if !matches!(component, std::path::Component::Normal(_)) {
            return Err(fail("SOURCE_UNSAFE"));
        }
        current.push(component);
        crate::platform::verify_history_source_owner(&current)
            .map_err(|error| history_security(&error))?;
    }
    use std::os::windows::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|error| io(&error))?;
    crate::platform::verify_history_source_handle(&file).map_err(|_| fail("SOURCE_UNSAFE"))?;
    let actual = crate::platform::history_handle_path(&file).map_err(|error| io(&error))?;
    let root_file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(
            windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS
                | windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
        )
        .open(root)
        .map_err(|error| io(&error))?;
    crate::platform::verify_history_source_handle(&root_file).map_err(|_| fail("SOURCE_UNSAFE"))?;
    if !actual
        .starts_with(crate::platform::history_handle_path(&root_file).map_err(|error| io(&error))?)
    {
        return Err(fail("SOURCE_UNSAFE"));
    }
    Ok(file)
}
fn discovery_entry<T>(
    result: Result<T>,
    send: &mut impl FnMut(Value) -> Result<()>,
) -> Result<Option<T>> {
    match result {
        Err(reason) if matches!(reason.as_str(), "SOURCE_MISSING" | "SOURCE_UNSAFE") => {
            send(json!({"type":"issue","reason":reason}))?;
            Ok(None)
        }
        result => result.map(Some),
    }
}

fn history_directory(path: &Path) -> Result<fs::ReadDir> {
    safe(
        &fs::symlink_metadata(path).map_err(|error| io(&error))?,
        true,
    )?;
    #[cfg(windows)]
    crate::platform::verify_history_source_owner(path).map_err(|error| history_security(&error))?;
    fs::read_dir(path).map_err(|error| io(&error))
}

#[derive(Default)]
struct Discovery {
    files: Vec<PathBuf>,
    entries: usize,
    path_bytes: usize,
}

impl Discovery {
    // Charge before sorting, including directories and non-history entries.
    fn charge(&mut self, path: &Path) -> Result<()> {
        self.entries += 1;
        self.path_bytes += path.as_os_str().len();
        if self.entries > MAX_DISCOVERY_ENTRIES || self.path_bytes > MAX_DISCOVERY_BYTES {
            return Err(fail("CONVERSATION_TOO_LARGE"));
        }
        Ok(())
    }
}

fn discover(
    path: &Path,
    agent: CaptureAgent,
    depth: usize,
    discovery: &mut Discovery,
    check: &impl Fn() -> Result<()>,
    send: &mut impl FnMut(Value) -> Result<()>,
) -> Result<()> {
    check()?;
    if depth > MAX_DISCOVERY_DEPTH {
        return Err(fail("CONVERSATION_TOO_LARGE"));
    }
    let entries = history_directory(path);
    let entries = if depth == 0 {
        entries?
    } else if let Some(entries) = discovery_entry(entries, send)? {
        entries
    } else {
        return Ok(());
    };
    let mut sorted = Vec::new();
    for entry in entries {
        check()?;
        if let Some(entry) = discovery_entry(entry.map_err(|e| io(&e)), send)? {
            discovery.charge(&entry.path())?;
            sorted.push(entry);
        }
    }
    sorted.sort_by_cached_key(|entry| {
        format!(
            "{}{}",
            entry.file_name().to_string_lossy(),
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                "/"
            } else {
                ""
            }
        )
    });
    for entry in sorted {
        check()?;
        let path = entry.path();
        let Some(stat) = discovery_entry(fs::symlink_metadata(&path).map_err(|e| io(&e)), send)?
        else {
            continue;
        };
        if stat.is_dir() && !stat.file_type().is_symlink() {
            if agent == CaptureAgent::Codex || depth == 0 {
                discover(&path, agent, depth + 1, discovery, check, send)?;
            }
        } else if agent == CaptureAgent::Codex
            || (depth == 1 && path.extension().is_some_and(|e| e == "jsonl"))
            || (depth == 0 && stat.file_type().is_symlink())
        {
            discovery.files.push(path);
        }
    }
    Ok(())
}
#[derive(Clone, Copy)]
enum FilePart {
    Head,
    Body,
}

struct HistoryFile {
    handle: File,
    agent: CaptureAgent,
    compressed: bool,
    length: u64,
}

impl HistoryFile {
    fn open(root: &Path, path: &Path, agent: CaptureAgent) -> Result<Self> {
        let before = fs::symlink_metadata(path).map_err(|error| io(&error))?;
        safe(&before, false)?;
        let compressed = agent == CaptureAgent::Codex
            && path
                .file_name()
                .is_some_and(|name| name.as_encoded_bytes().ends_with(b".jsonl.zst"));
        if !compressed
            && path
                .extension()
                .is_none_or(|extension| extension != "jsonl")
        {
            return Err(fail("FILE_INVALID"));
        }
        let handle = open_beneath(root, path)?;
        let stat = handle.metadata().map_err(|error| io(&error))?;
        safe(&stat, false)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if (before.dev(), before.ino(), before.created().ok())
                != (stat.dev(), stat.ino(), stat.created().ok())
            {
                return Err(fail("SOURCE_CHANGED"));
            }
        }
        Ok(Self {
            handle,
            agent,
            compressed,
            length: stat.len(),
        })
    }

    fn blocks(
        &mut self,
        part: FilePart,
        limit: Option<u64>,
        check: &impl Fn() -> Result<()>,
        mut consume: impl FnMut(&[u8]) -> Result<ControlFlow<()>>,
    ) -> Result<()> {
        self.handle.rewind().map_err(|error| io(&error))?;
        let mut source = BufReader::new(&mut self.handle);
        if self.compressed && matches!(part, FilePart::Head) {
            let line = zstd_first_line(&mut source, check)?;
            let bytes = limit.unwrap_or(line.len() as u64);
            let prefix = line
                .get(..bytes as usize)
                .ok_or_else(|| fail("SOURCE_CHANGED"))?;
            let _ = consume(prefix)?;
            return Ok(());
        }
        let mut decoder = self.compressed.then(zstd_decoder);
        let mut buffer = [0; 64 * 1024];
        let mut remaining = limit.unwrap_or(u64::MAX);
        while remaining > 0 {
            check()?;
            let length = remaining.min(buffer.len() as u64) as usize;
            let block = &mut buffer[..length];
            let read = match &mut decoder {
                Some(decoder) => zstd_block(decoder, &mut source, block, check)?,
                None => source.read(block).map_err(|error| io(&error))?,
            };
            if read == 0 {
                if limit.is_some() {
                    return Err(fail("SOURCE_CHANGED"));
                }
                break;
            }
            if consume(&block[..read])?.is_break() {
                break;
            }
            remaining -= read as u64;
        }
        Ok(())
    }
}

fn zstd_decoder() -> FrameDecoder {
    let mut decoder = FrameDecoder::new();
    decoder.set_max_window_size(MAX_ZSTD_WINDOW as u64);
    decoder
}

fn next_zstd_frame(
    decoder: &mut FrameDecoder,
    source: &mut impl BufRead,
    check: &impl Fn() -> Result<()>,
) -> Result<bool> {
    loop {
        check()?;
        if source.fill_buf().map_err(|error| io(&error))?.is_empty() {
            return Ok(false);
        }
        match decoder.reset(&mut *source) {
            Ok(()) => return Ok(true),
            Err(FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::SkipFrame {
                length,
                ..
            })) => {
                let mut remaining = length as usize;
                while remaining > 0 {
                    check()?;
                    let available = source.fill_buf().map_err(|e| io(&e))?.len();
                    if available == 0 {
                        return Err(fail("FILE_INVALID"));
                    }
                    let skip = remaining.min(available);
                    source.consume(skip);
                    remaining -= skip;
                }
            }
            Err(error) => return Err(zstd_error(&error)),
        }
    }
}

// ruzstd retains its history window until the frame ends. Close a preview
// after a real block so an unrelated later block need never be decoded.
fn zstd_first_line(
    source: &mut (impl BufRead + Seek),
    check: &impl Fn() -> Result<()>,
) -> Result<Vec<u8>> {
    let mut line = Vec::new();
    let mut decoder = zstd_decoder();
    loop {
        check()?;
        let frame_start = source.stream_position().map_err(|e| io(&e))?;
        let mut blocks = 1;
        loop {
            if !next_zstd_frame(&mut decoder, source, check)? {
                return Ok(line);
            }
            let mut finished = false;
            for _ in 0..blocks {
                check()?;
                finished = decoder
                    .decode_blocks(&mut *source, BlockDecodingStrategy::UptoBlocks(1))
                    .map_err(|error| zstd_error(&error))?;
                if finished {
                    break;
                }
            }
            if !finished {
                // Empty final raw block, followed by space for an optional checksum.
                decoder
                    .decode_blocks(
                        &[1, 0, 0, 0, 0, 0, 0][..],
                        BlockDecodingStrategy::UptoBlocks(1),
                    )
                    .map_err(|error| zstd_error(&error))?;
            }
            let bytes = decoder.collect().expect("finished frame");
            let newline = bytes.iter().position(|byte| *byte == b'\n');
            if line.len() + newline.unwrap_or(bytes.len()) > super::parser::MAX_RECORD_BYTES {
                return Err(fail("FILE_INVALID"));
            }
            if let Some(end) = newline {
                line.extend_from_slice(&bytes[..=end]);
                return Ok(line);
            }
            if finished {
                line.extend(bytes);
                break;
            }
            // A record can span blocks that refer back to the same frame window.
            source
                .seek(std::io::SeekFrom::Start(frame_start))
                .map_err(|e| io(&e))?;
            blocks += 1;
        }
    }
}

// A decoded frame can end in the middle of a JSONL record. Only the end of
// the compressed stream is EOF for the caller.
fn zstd_block(
    decoder: &mut FrameDecoder,
    source: &mut impl BufRead,
    output: &mut [u8],
    check: &impl Fn() -> Result<()>,
) -> Result<usize> {
    while decoder.can_collect() == 0 {
        check()?;
        if decoder.is_finished() && !next_zstd_frame(decoder, source, check)? {
            return Ok(0);
        }
        decoder
            .decode_blocks(&mut *source, BlockDecodingStrategy::UptoBlocks(1))
            .map_err(|error| zstd_error(&error))?;
    }
    decoder.read(output).map_err(|error| io(&error))
}

fn lines(
    file: &mut HistoryFile,
    limit: Option<u64>,
    check: &impl Fn() -> Result<()>,
    mut accept: impl FnMut(Option<&[u8]>, u64) -> Result<()>,
) -> Result<u64> {
    scan_lines(
        file,
        FilePart::Body,
        limit,
        check,
        |_, _| {},
        |line, offset| {
            accept(line, offset)?;
            Ok(Continue(()))
        },
    )
}

fn scan_lines(
    file: &mut HistoryFile,
    part: FilePart,
    limit: Option<u64>,
    check: &impl Fn() -> Result<()>,
    mut observe_bytes: impl FnMut(&[u8], &[u8]),
    mut accept: impl FnMut(Option<&[u8]>, u64) -> Result<ControlFlow<()>>,
) -> Result<u64> {
    let mut line = Vec::new();
    let mut offset = 0;
    let mut complete = 0;
    let mut oversized = false;
    let codex = file.agent == CaptureAgent::Codex;
    file.blocks(part, limit, check, |block| {
        let block_start = offset;
        for byte in block {
            offset += 1;
            if offset > MAX_EXPANDED_BYTES {
                return Err(fail("CONVERSATION_TOO_LARGE"));
            }
            if *byte == 10 {
                check()?;
                let valid = !oversized && std::str::from_utf8(&line).is_ok();
                complete = offset;
                if accept(valid.then_some(line.as_slice()), offset)?.is_break() {
                    observe_bytes(&block[..(offset - block_start) as usize], &[]);
                    return Ok(Break(()));
                }
                line.clear();
                oversized = false;
            } else if !oversized {
                if line.len() == super::parser::MAX_RECORD_BYTES {
                    // Even an unterminated Codex record can forget an earlier, completed turn.
                    if codex {
                        return Err(fail("FILE_INVALID"));
                    }
                    line.clear();
                    oversized = true;
                } else {
                    line.push(*byte);
                }
            }
        }
        let (through_newline, tail) = block.split_at(complete.saturating_sub(block_start) as usize);
        observe_bytes(through_newline, tail);
        Ok(Continue(()))
    })?;
    // A Codex writer can leave a complete JSON record without a final LF.
    // A partial append must stay outside both the projection and its MAC.
    if codex
        && offset > complete
        && std::str::from_utf8(&line).is_ok()
        && serde_json::from_slice::<serde::de::IgnoredAny>(&line).is_ok()
    {
        check()?;
        let _ = accept(Some(&line), offset)?;
        complete = offset;
    }
    Ok(complete)
}

fn prefix_mac(key: &[u8; 32]) -> Hmac<Sha256> {
    let mut hash = Hmac::<Sha256>::new_from_slice(key).expect("fixed key");
    hash.update(b"memnive-history-prefix-v1\0");
    hash
}

/// The complete records consumed in one pass. Recheck exactly those bytes,
/// allowing the source to have grown since it was opened.
struct FilePrefix {
    part: FilePart,
    bytes: u64,
    mac: [u8; 32],
}

impl FilePrefix {
    fn verify(
        &self,
        file: &mut HistoryFile,
        key: &[u8; 32],
        check: &impl Fn() -> Result<()>,
    ) -> Result<()> {
        let mut hash = prefix_mac(key);
        file.blocks(self.part, Some(self.bytes), check, |block| {
            hash.update(block);
            Ok(Continue(()))
        })?;
        hash.verify_slice(&self.mac)
            .map_err(|_| fail("SOURCE_CHANGED"))
    }
}

fn timestamp(value: &str, now: i64) -> Option<DateTime<FixedOffset>> {
    if value.as_bytes().get(17..19) == Some(b"60") {
        return None;
    }
    let time = chrono::DateTime::parse_from_rfc3339(value).ok()?;
    let millis = time.timestamp_millis();
    (millis >= 0 && millis <= now).then_some(time)
}
fn metadata(
    projection: Projection,
    now: i64,
) -> Result<(String, String, String, DateTime<FixedOffset>)> {
    let Projection::Metadata {
        id,
        cwd,
        timestamp: observed,
        session_id,
        source,
        originator,
        thread_source,
        session_mismatch,
    } = projection
    else {
        return Err(fail("FILE_INVALID"));
    };
    if originator
        .as_deref()
        .is_some_and(crate::host::delegated_codex_originator)
    {
        return Err(fail("CHILD_TASK"));
    }
    let started = timestamp(&observed, now).ok_or_else(|| fail("FILE_INVALID"))?;
    if !source
        .as_deref()
        .is_some_and(|s| matches!(s, "cli" | "vscode" | "exec"))
        || thread_source.as_deref().is_some_and(|s| s != "user")
        || session_mismatch
    {
        return Err(fail("FILE_INVALID"));
    }
    Ok((id.clone(), cwd, session_id.unwrap_or(id), started))
}
#[derive(Clone, Copy)]
pub(super) enum ReadMode<'a> {
    List,
    Import(&'a (dyn Fn(&str) -> Result<bool> + Sync)),
}

pub(crate) fn list_sessions(
    input: &Input,
    cancel: &memnive_core::Cancel,
    exchange: impl FnMut(Value) -> Result<()>,
) -> Result<()> {
    read_inner(
        input,
        ReadMode::List,
        parallelism(),
        || cancel.check().map_err(|_| fail("CANCELLED")),
        exchange,
    )
}

pub(crate) fn read_fresh(
    input: &Input,
    cancel: &memnive_core::Cancel,
    selected: impl Fn(&str) -> Result<bool> + Sync,
    exchange: impl FnMut(Value) -> Result<()>,
) -> Result<()> {
    read_inner(
        input,
        ReadMode::Import(&selected),
        parallelism(),
        || cancel.check().map_err(|_| fail("CANCELLED")),
        exchange,
    )
}

struct PendingMessage<'a> {
    session: Cow<'a, str>,
    cwd: String,
    speaker: String,
    content: String,
    observed: String,
    media: usize,
}

struct PendingTurn<'a> {
    id: String,
    messages: Vec<PendingMessage<'a>>,
    bytes: usize,
}

const MAX_TURN_BYTES: usize = memnive_protocol::frame::MAX_JSON_PAYLOAD_BYTES;

impl<'a> PendingTurn<'a> {
    fn new(id: String) -> Self {
        Self {
            id,
            messages: Vec::new(),
            bytes: 0,
        }
    }

    fn push(&mut self, message: PendingMessage<'a>) {
        if self.bytes > MAX_TURN_BYTES {
            return;
        }
        self.bytes += message.cwd.capacity()
            + message.speaker.capacity()
            + message.content.capacity()
            + message.observed.capacity();
        if let Cow::Owned(session) = &message.session {
            self.bytes += session.capacity();
        }
        let capacity = self.messages.capacity();
        self.messages.push(message);
        self.bytes += (self.messages.capacity() - capacity) * size_of::<PendingMessage>();
        if self.bytes > MAX_TURN_BYTES {
            self.messages = Vec::new();
        }
    }
}

struct FileOutput<'a> {
    input: &'a Input,
    ordinal: usize,
    occurrences: HashMap<String, usize>,
}

impl<'a> FileOutput<'a> {
    fn new(input: &'a Input) -> Self {
        Self {
            input,
            ordinal: 0,
            occurrences: HashMap::new(),
        }
    }

    fn finish_turn(
        &mut self,
        turn: PendingTurn<'_>,
        completed_at: std::result::Result<(&str, DateTime<FixedOffset>), &'static str>,
        send: &mut impl FnMut(Value) -> Result<()>,
    ) -> Result<()> {
        let completed_at = if turn.bytes > MAX_TURN_BYTES {
            Err("EVENT_FRAME_TOO_LARGE")
        } else {
            completed_at.and_then(|time| {
                if turn
                    .messages
                    .iter()
                    .any(|message| message.session.is_empty())
                {
                    Err("RECORD_INVALID")
                } else {
                    Ok(time)
                }
            })
        };
        let (completed_at, instant) = match completed_at {
            Ok(value) => value,
            Err(reason) => {
                send(json!({"type":"issue","reason":reason}))?;
                return Ok(());
            }
        };

        for message in &turn.messages {
            let reason = match self
                .input
                .capture
                .lookup(self.input.agent, Path::new(&message.cwd))
            {
                Ok(cutoff) if cutoff.is_some_and(|since| instant >= since) => "AFTER_CAPTURE_START",
                Ok(_) => continue,
                Err(_) => "RECORD_INVALID",
            };
            send(json!({"type":"issue","reason":reason}))?;
            return Ok(());
        }
        let canonical = |time: DateTime<FixedOffset>| {
            time.to_utc()
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        };
        let chunk_completed_at = canonical(instant);
        for message in turn.messages {
            let observed_at = canonical(DateTime::parse_from_rfc3339(&message.observed).expect(
                "each reader validates message timestamps before emitting a completed turn",
            ));
            let mut chunks = chunks::prepare(
                &self.input.keys,
                self.input.agent.source(),
                &message.session,
                &turn.id,
                &message.speaker,
                &message.content,
            );
            if chunks.is_empty() {
                send(json!({"type":"issue","reason":"RECORD_EMPTY_AFTER_REDACTION"}))?;
                continue;
            }
            let original = chunks[0].event.clone();
            let occurrence = self.occurrences.entry(original.clone()).or_default();
            if *occurrence > 0 {
                let event = self.input.keys.digest(&json!([
                    format!("personal-{}-occurrence-v3", self.input.agent.source()),
                    original,
                    *occurrence
                ]));
                for chunk in &mut chunks {
                    chunk.event = event.clone();
                }
            }
            *occurrence += 1;
            self.ordinal += 1;
            let messages: Vec<_> = chunks
                .iter()
                .map(|chunk| {
                    json!({
                        "type": "chunk",
                        "chunk": chunk,
                        "directory": message.cwd,
                        "observedAt": observed_at,
                        "completedAt": chunk_completed_at,
                        "ordinal": self.ordinal
                    })
                })
                .collect();
            if messages
                .iter()
                .any(|message| memnive_protocol::frame::encode_frame(message).is_err())
            {
                send(json!({"type":"issue","reason":"EVENT_FRAME_TOO_LARGE"}))?;
                continue;
            }
            for message in messages {
                send(message)?;
            }
            send(json!({"type":"count","name":"chunks","amount":chunks.len()}))?;
            if message.speaker == "user" {
                send(json!({"type":"count","name":"media","amount":message.media}))?;
            }
            send(json!({
                "type": "event",
                "event": chunks[0].event,
                "session": chunks[0].session,
                "chunks": chunks.len(),
                "observedAt": message.observed,
                "directory": message.cwd,
                "completedAt": completed_at
            }))?;
        }
        Ok(())
    }
}

fn parallelism() -> usize {
    thread::available_parallelism().map_or(1, usize::from)
}

pub(super) fn read_inner(
    input: &Input,
    mode: ReadMode,
    workers: usize,
    check: impl Fn() -> Result<()> + Sync,
    mut exchange: impl FnMut(Value) -> Result<()>,
) -> Result<()> {
    check()?;
    safe(
        &fs::symlink_metadata(&input.root).map_err(|error| io(&error))?,
        true,
    )?;
    #[cfg(windows)]
    crate::platform::verify_history_source_owner(&input.root)
        .map_err(|error| history_security(&error))?;
    let root = fs::canonicalize(&input.root).map_err(|error| io(&error))?;
    let mut sequence = 0;
    let mut send = |mut message: Value| {
        check()?;
        sequence += 1;
        message["sequence"] = json!(sequence);
        exchange(message)
    };
    send(json!({"type":"source"}))?;
    let agent = input.agent;
    if agent == CaptureAgent::Agy {
        let mut budget = Budget(MAX_OUTPUT_BYTES);
        return agy::read(
            input,
            mode,
            &root,
            &check,
            &mut |message| {
                if message["type"] == "file" {
                    budget = Budget(MAX_OUTPUT_BYTES);
                }
                // Agy reports failed conversations as issues outside the file.
                if matches!(message["type"].as_str(), Some("chunk" | "event")) {
                    budget.output(&message)?;
                }
                send(message)
            },
            |_| {},
        );
    };
    let mut discovery = Discovery::default();
    discover(&root, agent, 0, &mut discovery, &check, &mut send)?;
    let files = discovery.files;
    let parser = HistoryParser::new().map_err(|_| fail("READER_FAILED"))?;
    let reader = FileReader {
        input,
        mode,
        root: &root,
        parser: &parser,
    };
    let workers = workers.clamp(1, 8).min(files.len());
    if workers <= 1 {
        reader.serial(&files, &check, &mut send)?;
    } else {
        reader.parallel(&files, workers, &check, &mut send)?;
    }
    send(json!({"type":"done"}))?;
    Ok(())
}

struct FileReader<'a> {
    mode: ReadMode<'a>,
    input: &'a Input,
    root: &'a Path,
    parser: &'a HistoryParser,
}

struct BufferedFile {
    messages: Vec<Box<[u8]>>,
    bytes: Result<u64>,
}

impl BufferedFile {
    fn replay(self, send: &mut impl FnMut(Value) -> Result<()>) -> Result<u64> {
        for message in self.messages {
            send(serde_json::from_slice(&message).map_err(|_| fail("READER_FAILED"))?)?;
        }
        self.bytes
    }
}

struct FilePool<'a> {
    jobs: mpsc::Sender<(&'a Path, mpsc::SyncSender<BufferedFile>)>,
    stopped: &'a AtomicBool,
}

impl Drop for FilePool<'_> {
    fn drop(&mut self) {
        // Closing the job channel wakes idle workers. Active reads also check this flag.
        self.stopped.store(true, Ordering::Relaxed);
    }
}

impl<'a> FilePool<'a> {
    fn read(&self, path: &'a Path) -> Result<mpsc::Receiver<BufferedFile>> {
        let (sender, result) = mpsc::sync_channel(1);
        self.jobs
            .send((path, sender))
            .map_err(|_| fail("READER_FAILED"))?;
        Ok(result)
    }
}

impl FileReader<'_> {
    fn serial(
        &self,
        files: &[PathBuf],
        check: &impl Fn() -> Result<()>,
        send: &mut impl FnMut(Value) -> Result<()>,
    ) -> Result<()> {
        self.deliver(files, send, |_, path, send| {
            let mut budget = Budget(MAX_OUTPUT_BYTES);
            self.parse(path, check, &mut |message| {
                if message["type"] != "count" {
                    budget.output(&message)?;
                }
                send(message)
            })
        })
    }

    fn parallel(
        &self,
        files: &[PathBuf],
        workers: usize,
        check: &(impl Fn() -> Result<()> + Sync),
        send: &mut impl FnMut(Value) -> Result<()>,
    ) -> Result<()> {
        let stopped = AtomicBool::new(false);
        let worker_check = || {
            if stopped.load(Ordering::Relaxed) {
                return Err(fail("CANCELLED"));
            }
            check()
        };
        thread::scope(|scope| {
            let (jobs, receiver) = mpsc::channel();
            let receiver = Arc::new(Mutex::new(receiver));
            let pool = FilePool {
                jobs,
                stopped: &stopped,
            };
            let mut started = false;
            for _ in 0..workers.min(READ_AHEAD_FILES) {
                let receiver = Arc::clone(&receiver);
                let worker_check = &worker_check;
                let worker = thread::Builder::new().spawn_scoped(scope, move || {
                    loop {
                        let job = receiver.lock().expect("history job queue poisoned").recv();
                        let Ok((path, reply)) = job else { break };
                        if reply.send(self.buffer(path, worker_check)).is_err() {
                            break;
                        }
                    }
                });
                if worker.is_err() {
                    break;
                }
                started = true;
            }
            drop(receiver);
            if !started {
                return self.serial(files, check, send);
            }

            let mut reads = files.iter().map(|path| pool.read(path));
            let mut pending: VecDeque<_> = reads
                .by_ref()
                .take(READ_AHEAD_FILES)
                .collect::<Result<_>>()?;
            let result = self.deliver(files, send, |index, _, send| {
                // The previous file has finished replay, freeing one slot in discovery order.
                if index > 0
                    && let Some(read) = reads.next()
                {
                    pending.push_back(read?);
                }
                pending
                    .pop_front()
                    .expect("every discovered file has a pending read")
                    .recv()
                    .map_err(|_| fail("READER_FAILED"))?
                    .replay(send)
            });
            drop(pool);
            result
        })
    }

    fn buffer(&self, path: &Path, check: &impl Fn() -> Result<()>) -> BufferedFile {
        let mut messages = Vec::new();
        let mut counts = BTreeMap::<String, u64>::new();
        let mut budget = Budget(MAX_OUTPUT_BYTES);
        let bytes = self.parse(path, check, &mut |message| {
            check()?;
            if message["type"] == "count" {
                let name = message["name"].as_str().expect("reader count name");
                let amount = message["amount"].as_u64().expect("reader count amount");
                if let Some(total) = counts.get_mut(name) {
                    *total += amount;
                } else {
                    counts.insert(name.to_owned(), amount);
                }
            } else {
                messages.push(budget.output(&message)?);
            }
            Ok(())
        });
        messages.extend(counts.into_iter().map(|(name, amount)| {
            serde_json::to_vec(&json!({"type":"count","name":name,"amount":amount}))
                .expect("valid count")
                .into_boxed_slice()
        }));
        BufferedFile { messages, bytes }
    }

    fn deliver<F>(
        &self,
        files: &[PathBuf],
        send: &mut F,
        mut read: impl FnMut(usize, &Path, &mut F) -> Result<u64>,
    ) -> Result<()>
    where
        F: FnMut(Value) -> Result<()>,
    {
        for (index, path) in files.iter().enumerate() {
            send(json!({"type":"count","name":"files","amount":1}))?;
            match read(index, path, send) {
                Ok(bytes) => {
                    send(json!({"type":"count","name":"processedFiles","amount":1}))?;
                    send(json!({"type":"count","name":"processedBytes","amount":bytes}))?;
                }
                Err(reason)
                    if matches!(
                        reason.as_str(),
                        "SOURCE_UNSAFE"
                            | "SOURCE_MISSING"
                            | "SOURCE_CHANGED"
                            | "LAUNCH_DIRECTORY_UNKNOWN"
                            | "TIMESTAMP_INVALID"
                            | "RECORD_INVALID"
                            | "AFTER_CAPTURE_START"
                            | "CHILD_TASK"
                            | "FILE_INVALID"
                            | "CONVERSATION_TOO_LARGE"
                    ) =>
                {
                    send(json!({"type":"issue","reason":reason}))?;
                }
                Err(reason) => return Err(reason),
            }
        }
        Ok(())
    }

    fn parse(
        &self,
        path: &Path,
        check: &impl Fn() -> Result<()>,
        send: &mut impl FnMut(Value) -> Result<()>,
    ) -> Result<u64> {
        check()?;
        let input = self.input;
        let mut file = HistoryFile::open(self.root, path, input.agent)?;
        let mut session = self.parser.session();
        let head = read_head(input, path, &mut session, &mut file, check)?;
        let bytes = match self.mode {
            ReadMode::Import(selected) if selected(&head.directory)? => {
                self.import_body(&head.directory, &mut file, &mut session, check, send)?
            }
            ReadMode::List | ReadMode::Import(_) => head.prefix.bytes,
        };
        head.prefix
            .verify(&mut file, &input.keys.fingerprint, check)?;
        if matches!(self.mode, ReadMode::List) {
            send(session_listing(input, &head.directory, head.started)?)?;
        }
        Ok(bytes)
    }

    fn import_body(
        &self,
        directory: &str,
        file: &mut HistoryFile,
        session: &mut HistorySession<'_>,
        check: &impl Fn() -> Result<()>,
        send: &mut impl FnMut(Value) -> Result<()>,
    ) -> Result<u64> {
        let input = self.input;
        send(json!({"type":"file","directory":directory}))?;
        let prefix = match input.agent {
            CaptureAgent::Codex => {
                let (meta, prefix) = codex_metadata(input, session, file, check)?;
                if meta.cwd != directory {
                    return Err(fail("SOURCE_CHANGED"));
                }
                read_codex(input, meta, check, send)?;
                prefix
            }
            CaptureAgent::ClaudeCode => {
                let prefix =
                    hashed_lines(input, file, FilePart::Body, check, |_, _| Ok(Continue(())))?;
                claude::read(input, session, file, prefix.bytes, directory, check, send)?;
                prefix
            }
            CaptureAgent::Agy => unreachable!("agy uses its conversation reader"),
        };
        send(json!({"type":"count","name":"eligibleFiles","amount":1}))?;
        send(json!({"type":"count","name":"bytes","amount":prefix.bytes}))?;
        prefix.verify(file, &input.keys.fingerprint, check)?;
        Ok(prefix.bytes)
    }
}

struct SessionHead {
    directory: String,
    started: DateTime<FixedOffset>,
    prefix: FilePrefix,
}

fn session_listing(
    input: &Input,
    directory: &str,
    started: DateTime<FixedOffset>,
) -> Result<Value> {
    let cutoff = input
        .capture
        .lookup(input.agent, Path::new(directory))
        .map_err(|_| fail("RECORD_INVALID"))?;
    if cutoff.is_some_and(|since| started >= since) {
        return Err(fail("AFTER_CAPTURE_START"));
    }
    Ok(json!({"type":"session","directory":directory,"startedAt":started.to_rfc3339()}))
}

fn read_head(
    input: &Input,
    path: &Path,
    parser: &mut HistorySession<'_>,
    file: &mut HistoryFile,
    check: &impl Fn() -> Result<()>,
) -> Result<SessionHead> {
    let mut cwd = None;
    let mut started = None;
    let prefix = hashed_lines(input, file, FilePart::Head, check, |line, _| {
        match input.agent {
            CaptureAgent::Codex => {
                let projection = project_line(parser, line)?.ok_or_else(|| fail("FILE_INVALID"))?;
                if let Projection::Issue { reason } = &projection
                    && reason == "CHILD_TASK"
                {
                    return Err(fail("CHILD_TASK"));
                }
                let (_, directory, _, time) = metadata(projection, input.now)?;
                cwd = Some(directory);
                started = Some(time);
            }
            CaptureAgent::ClaudeCode => {
                if let Some(row) = claude::project(parser, line)? {
                    if cwd.is_none() {
                        cwd = row.cwd;
                    }
                    if started.is_none() {
                        started = row
                            .timestamp
                            .as_deref()
                            .and_then(|time| timestamp(time, input.now));
                    }
                }
            }
            CaptureAgent::Agy => unreachable!("agy uses its conversation reader"),
        }
        Ok(if cwd.is_some() && started.is_some() {
            Break(())
        } else {
            Continue(())
        })
    })?;
    let directory = match input.agent {
        CaptureAgent::ClaudeCode => claude::launch_directory(cwd, path)?,
        _ => cwd.ok_or_else(|| fail("FILE_INVALID"))?,
    };
    Ok(SessionHead {
        directory,
        started: started.ok_or_else(|| fail("TIMESTAMP_INVALID"))?,
        prefix,
    })
}

struct CodexFile {
    thread: String,
    cwd: String,
    session: String,
    forget_turns: HashSet<Arc<str>>,
    records: Vec<CodexRecord>,
}

enum CodexRecord {
    CountOnly,
    Issue(String),
    Projected(Box<Projection>),
}

fn hashed_lines(
    input: &Input,
    file: &mut HistoryFile,
    part: FilePart,
    check: &impl Fn() -> Result<()>,
    accept: impl FnMut(Option<&[u8]>, u64) -> Result<ControlFlow<()>>,
) -> Result<FilePrefix> {
    if matches!(part, FilePart::Body) && !file.compressed && file.length > MAX_EXPANDED_BYTES {
        return Err(fail("CONVERSATION_TOO_LARGE"));
    }
    let mut hash = prefix_mac(&input.keys.fingerprint);
    let mut complete_hash = hash.clone();
    let mut hashed = 0;
    // Compressed lengths are unrelated to the number of decoded bytes.
    let limit = (!file.compressed).then_some(file.length);
    let bytes = scan_lines(
        file,
        part,
        limit,
        check,
        |through_newline, tail| {
            hashed += (through_newline.len() + tail.len()) as u64;
            if !through_newline.is_empty() {
                hash.update(through_newline);
                complete_hash.clone_from(&hash);
            }
            hash.update(tail);
        },
        accept,
    )?;
    Ok(FilePrefix {
        part,
        bytes,
        mac: (if hashed == bytes { hash } else { complete_hash })
            .finalize()
            .into_bytes()
            .into(),
    })
}

fn codex_metadata(
    input: &Input,
    parser: &mut HistorySession<'_>,
    file: &mut HistoryFile,
    check: &impl Fn() -> Result<()>,
) -> Result<(CodexFile, FilePrefix)> {
    let mut meta = None;
    let mut forget_calls = Vec::new();
    let mut open_turn: Option<Arc<str>> = None;
    let mut records = Vec::new();
    let mut budget = Budget(MAX_PROJECTED_BYTES);
    let prefix = hashed_lines(input, file, FilePart::Body, check, |line, _| {
        // Account even for empty/invalid lines, which still occupy a record.
        budget.charge(2 * size_of::<CodexRecord>() + 32)?;
        let record = match project_line(parser, line)? {
            Some(projection @ Projection::Metadata { .. }) => {
                let (thread, cwd, session, _) = metadata(projection, input.now)?;
                let current = (thread, cwd, session);
                if meta.as_ref().is_some_and(|meta| *meta != current) {
                    return Err(fail("FILE_INVALID"));
                }
                meta = Some(current);
                CodexRecord::CountOnly
            }
            Some(Projection::Forget { turn, thread }) => {
                // Explicit IDs can refer to an earlier turn, even after completion.
                // Include the temporary vector and the final set of shared IDs.
                budget.charge(
                    256 + thread.as_ref().map_or(0, String::capacity)
                        + turn.as_ref().map_or(0, String::capacity),
                )?;
                forget_calls.push((thread, turn.map(Arc::from).or_else(|| open_turn.clone())));
                CodexRecord::CountOnly
            }
            Some(Projection::Issue { reason }) => {
                if matches!(reason.as_str(), "FILE_INVALID" | "CHILD_TASK") {
                    return Err(reason);
                }
                budget.charge(reason.capacity())?;
                CodexRecord::Issue(reason)
            }
            None => CodexRecord::Issue("RECORD_INVALID".into()),
            Some(projection) => {
                let bytes = |s: &Option<String>| s.as_ref().map_or(0, String::capacity);
                let strings = match &projection {
                    Projection::Context { cwd } => bytes(cwd),
                    Projection::Started { turn } => 2 * bytes(turn),
                    Projection::Complete { turn, timestamp } => bytes(turn) + bytes(timestamp),
                    Projection::Message {
                        speaker,
                        content,
                        timestamp,
                        turn,
                        thread,
                        ..
                    } => {
                        speaker.capacity()
                            + bytes(content)
                            + bytes(timestamp)
                            + bytes(turn)
                            + bytes(thread)
                    }
                    Projection::Metadata { .. }
                    | Projection::Forget { .. }
                    | Projection::Issue { .. } => unreachable!(),
                };
                budget.charge(size_of::<Projection>() + strings)?;
                match &projection {
                    Projection::Started { turn } => open_turn = turn.as_deref().map(Arc::from),
                    Projection::Complete { turn, .. }
                        if turn.as_deref() == open_turn.as_deref() =>
                    {
                        open_turn = None;
                    }
                    _ => {}
                }
                CodexRecord::Projected(Box::new(projection))
            }
        };
        records.push(record);
        Ok(Continue(()))
    })?;
    let (thread, cwd, session) = meta.ok_or_else(|| fail("FILE_INVALID"))?;
    let mut forget_turns = HashSet::new();
    for (owner, turn) in forget_calls {
        if owner.as_ref().is_none_or(|id| id == &thread) {
            // With neither a turn ID nor an open turn, no safe attribution is possible.
            forget_turns.insert(turn.ok_or_else(|| fail("FILE_INVALID"))?);
        }
    }
    Ok((
        CodexFile {
            thread,
            cwd,
            session,
            forget_turns,
            records,
        },
        prefix,
    ))
}

fn read_codex(
    input: &Input,
    meta: CodexFile,
    check: &impl Fn() -> Result<()>,
    send: &mut impl FnMut(Value) -> Result<()>,
) -> Result<()> {
    let mut turn = None;
    let mut output = FileOutput::new(input);
    let mut invalid_record = false;
    for record in meta.records {
        check()?;
        send(json!({"type":"count","name":"records","amount":1}))?;
        let projection = match record {
            CodexRecord::CountOnly => continue,
            CodexRecord::Issue(reason) => Projection::Issue { reason },
            CodexRecord::Projected(projection) => *projection,
        };
        match projection {
            Projection::Metadata { .. }
            | Projection::Forget { .. }
            | Projection::Context { .. } => {}
            Projection::Started { turn: new } => {
                if let Some(previous) = turn.take() {
                    output.finish_turn(previous, Err("TURN_INCOMPLETE"), send)?;
                }
                invalid_record = false;
                turn = new.map(PendingTurn::new);
            }
            Projection::Complete {
                turn: current,
                timestamp: completed_at,
            } => {
                if current.as_ref() != turn.as_ref().map(|turn| &turn.id) {
                    send(json!({"type":"issue","reason":"TURN_INVALID"}))?;
                } else if let Some(completed) = turn.take() {
                    if invalid_record {
                        continue;
                    }
                    let completed_at = completed_at
                        .as_deref()
                        .and_then(|value| {
                            timestamp(value, input.now).map(|instant| (value, instant))
                        })
                        .ok_or("TIMESTAMP_INVALID");
                    output.finish_turn(completed, completed_at, send)?;
                }
            }
            Projection::Issue { reason } => {
                // An unreadable record could hide a forget call.
                invalid_record |= reason == "RECORD_INVALID";
                send(json!({"type":"issue","reason":reason}))?;
            }
            Projection::Message {
                speaker,
                content,
                timestamp: observed,
                media,
                item,
                turn: current,
                thread,
            } => {
                let Some(turn) = turn.as_mut().filter(|turn| {
                    current.as_ref().map_or(!item, |id| id == &turn.id)
                        && thread.as_ref().map_or(!item, |id| id == &meta.thread)
                }) else {
                    send(json!({"type":"issue","reason":"TURN_INVALID"}))?;
                    continue;
                };
                if meta.forget_turns.contains(turn.id.as_str()) {
                    send(json!({"type":"issue","reason":"FORGET_TURN"}))?;
                    continue;
                }
                let Some(observed) = observed.filter(|value| timestamp(value, input.now).is_some())
                else {
                    send(json!({"type":"issue","reason":"TIMESTAMP_INVALID"}))?;
                    continue;
                };
                let Some(content) = content.filter(|content| !content.is_empty()) else {
                    send(json!({"type":"issue","reason":"RECORD_INVALID"}))?;
                    continue;
                };
                turn.push(PendingMessage {
                    session: Cow::Borrowed(&meta.session),
                    cwd: meta.cwd.clone(),
                    speaker,
                    content,
                    observed,
                    media,
                });
            }
        }
    }
    if let Some(incomplete) = turn {
        output.finish_turn(incomplete, Err("TURN_INCOMPLETE"), send)?;
    }
    Ok(())
}

#[cfg(test)]
mod budget_tests {
    use super::*;

    #[test]
    fn imports_five_thousand_short_messages_in_one_file() {
        use std::io::Write;
        let home = tempfile::tempdir().unwrap();
        let input = Input {
            agent: CaptureAgent::Codex,
            root: home.path().into(),
            now: 1800000000000,
            capture: Default::default(),
            keys: Keys {
                fingerprint: [1; 32],
                redaction: [2; 32],
            },
        };
        let mut file =
            std::io::BufWriter::new(File::create(home.path().join("long.jsonl")).unwrap());
        let time = "2000-01-01T00:00:00Z";
        let header = |id: &str| {
            json!({
                "type":"session_meta",
                "payload":{"id":id,"cwd":home.path(),"timestamp":time,"source":"cli","originator":"codex-tui"}
            })
        };
        writeln!(file, "{}", header("session")).unwrap();
        for i in 0..5000 {
            let turn = i.to_string();
            for payload in [
                json!({"type":"task_started","turn_id":turn}),
                json!({"type":"user_message","message":format!("question {i}")}),
                json!({"type":"task_complete","turn_id":turn}),
            ] {
                writeln!(
                    file,
                    "{}",
                    json!({"type":"event_msg","timestamp":time,"payload":payload})
                )
                .unwrap();
            }
        }
        file.flush().unwrap();
        // A second file enables parallel prefetch.
        std::fs::write(
            home.path().join("second.jsonl"),
            format!("{}\n", header("other")),
        )
        .unwrap();
        let mut chunks = 0;
        read_inner(
            &input,
            ReadMode::Import(&|_| Ok(true)),
            2,
            || Ok(()),
            |message| {
                assert_ne!(message["type"], "issue", "{message}");
                chunks += usize::from(message["type"] == "chunk");
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(chunks, 5000);
    }

    #[test]
    fn discovery_limits_apply_before_sorting_or_recursing() {
        let mut discovery = Discovery {
            entries: MAX_DISCOVERY_ENTRIES,
            ..Default::default()
        };
        let path = Path::new("test.jsonl");
        assert_eq!(
            discovery.charge(path).unwrap_err(),
            "CONVERSATION_TOO_LARGE"
        );
        discovery.entries = 0;
        discovery.path_bytes = MAX_DISCOVERY_BYTES;
        assert_eq!(
            discovery.charge(path).unwrap_err(),
            "CONVERSATION_TOO_LARGE"
        );
        assert_eq!(
            discover(
                path,
                CaptureAgent::Codex,
                MAX_DISCOVERY_DEPTH + 1,
                &mut discovery,
                &|| Ok(()),
                &mut |_| Ok(())
            )
            .unwrap_err(),
            "CONVERSATION_TOO_LARGE"
        );
    }

    #[test]
    fn projection_and_nested_output_stop_at_the_byte_limit() {
        let mut budget = Budget(MAX_PROJECTED_BYTES);
        budget.charge(MAX_PROJECTED_BYTES).unwrap();
        assert_eq!(budget.charge(1).unwrap_err(), "CONVERSATION_TOO_LARGE");

        let mut budget = Budget(64 * 1024);
        let chunk = json!({"type":"chunk","chunk":{"content":"x".repeat(40 * 1024)}});
        budget.output(&chunk).unwrap();
        assert_eq!(budget.output(&chunk).unwrap_err(), "CONVERSATION_TOO_LARGE");
    }
}
