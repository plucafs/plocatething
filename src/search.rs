use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use rune::{Latest, Waker};

/// Debounce window between the last keystroke and dispatching a query.
const DEBOUNCE: Duration = Duration::from_millis(120);

/// One row in the results table.
///
/// `plocate` on this system prints directories without a trailing slash, so a
/// filesystem call is the only way to tell a folder from a file. It happens
/// on the worker thread: measured at ~2 us per path warm and ~76 us on a
/// cold cache, so a 1000-result search adds 2-76 ms that the UI never sees.
#[derive(Debug, Clone)]
pub struct Hit {
    pub path: PathBuf,
    pub is_dir: bool,
}

pub const TYPE_DOCUMENTS: u8 = 1 << 0;
pub const TYPE_IMAGES: u8 = 1 << 1;
pub const TYPE_AUDIO: u8 = 1 << 2;
pub const TYPE_VIDEO: u8 = 1 << 3;
pub const TYPE_ARCHIVES: u8 = 1 << 4;
pub const TYPE_CODE: u8 = 1 << 5;
pub const TYPE_DIRECTORIES: u8 = 1 << 6;

pub fn type_bit_for_path(path: &std::path::Path, is_dir: bool) -> u8 {
    if is_dir {
        return TYPE_DIRECTORIES;
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return 0;
    };
    match ext.to_ascii_lowercase().as_str() {
        "pdf" | "txt" | "md" | "markdown" | "doc" | "docx" | "odt" | "rtf" | "tex" | "csv"
        | "xls" | "xlsx" | "ppt" | "pptx" | "epub" | "log" => TYPE_DOCUMENTS,
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "svg" | "tif" | "tiff" | "ico"
        | "heic" | "avif" | "raw" => TYPE_IMAGES,
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "opus" | "aac" | "wma" | "mid" | "midi" => {
            TYPE_AUDIO
        }
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "m4v" | "wmv" | "flv" | "mpg" | "mpeg" => {
            TYPE_VIDEO
        }
        "zip" | "tar" | "gz" | "xz" | "bz2" | "zst" | "7z" | "rar" | "tgz" | "tbz2" | "txz"
        | "lz" | "lz4" => TYPE_ARCHIVES,
        "rs" | "toml" | "json" | "yaml" | "yml" | "xml" | "html" | "htm" | "css" | "scss"
        | "sass" | "less" | "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "py" | "rb" | "go"
        | "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "sh" | "bash" | "zsh" | "java"
        | "kt" | "kts" | "swift" | "lua" | "sql" | "php" | "pl" | "ex" | "exs" | "hs" | "ml"
        | "zig" | "nix" | "vue" | "svelte" | "dart" | "r" | "scala" | "clj" | "elm" | "asm"
        | "s" => TYPE_CODE,
        _ => 0,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Plocate,
    Fd,
}

impl Backend {
    pub fn from_setting(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "plocate" => Some(Self::Plocate),
            "fd" => Some(Self::Fd),
            _ => None,
        }
    }

    pub fn as_setting(self) -> &'static str {
        match self {
            Self::Plocate => "plocate",
            Self::Fd => "fd",
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::Plocate => 0,
            Self::Fd => 1,
        }
    }

    pub fn from_index(index: usize) -> Self {
        match index {
            1 => Self::Fd,
            _ => Self::Plocate,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// `-b` (true) searches only the filename, `-w` (false) the whole path.
    pub basename: bool,
    /// `-i`
    pub ignore_case: bool,
    /// `--limit`
    pub limit: usize,
    /// Bitmask of file type categories to keep; 0 means every type.
    pub types: u8,
    /// Minimum query length before a search is dispatched.
    pub min_query_chars: usize,
    /// Which search backend to run.
    pub backend: Backend,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            basename: true,
            ignore_case: true,
            limit: 1000,
            types: 0,
            min_query_chars: 3,
            backend: Backend::Plocate,
        }
    }
}

pub struct Batch {
    pub query: String,
    pub hits: Vec<Hit>,
    /// `plocate` stopped at `--limit`, so more matches probably exist.
    pub truncated: bool,
    pub elapsed: Duration,
    /// Errors are surfaced in the status bar instead of a modal.
    pub error: Option<String>,
}

/// Runs `plocate` off the UI thread through Rune's latest-wins worker pool.
///
/// Keystrokes are coalesced with a debounce, stale results are dropped by
/// `Latest`, and identical consecutive queries are not re-dispatched.
pub struct Searcher {
    latest: Latest<Batch>,
    /// Last query actually dispatched, to avoid re-spawning an identical one.
    last: Option<(String, Options, Vec<PathBuf>)>,
}

impl Searcher {
    pub fn new() -> Self {
        Self {
            latest: Latest::default().debounce(DEBOUNCE),
            last: None,
        }
    }

    /// Attaches the app waker given by `AppSpec::setup`.
    pub fn set_waker(&self, waker: Waker) {
        self.latest.set_waker(waker);
    }

    /// Called whenever the query, an option, or the active search paths changed.
    pub fn request(&mut self, query: &str, opts: Options, paths: &[PathBuf]) {
        if query.trim().chars().count() < opts.min_query_chars {
            if self.last.take().is_some() {
                self.latest.cancel();
            }
            return;
        }
        let key = (query.to_owned(), opts, paths.to_vec());
        if self.last.as_ref() == Some(&key) {
            return;
        }
        self.last = Some(key.clone());
        self.latest.request(key, |(query, opts, paths)| {
            run_search(&query, &opts, &paths)
        });
    }

    /// True when a query has been asked for but its batch has not landed yet.
    pub fn is_pending(&self) -> bool {
        self.last.is_some() && self.latest.is_pending()
    }

    /// Collects the newest landed batch, if any.
    pub fn poll(&mut self) -> Option<Batch> {
        self.latest.take()
    }

    /// Drops the current query and any result, including an identical retry.
    pub fn cancel(&mut self) {
        self.last = None;
        self.latest.cancel();
    }
}

fn run_search(query: &str, opts: &Options, paths: &[PathBuf]) -> Batch {
    match opts.backend {
        Backend::Plocate => run_plocate(query, opts, paths),
        Backend::Fd => run_fd(query, opts, paths),
    }
}

fn fd_error(query: &str, started: Instant, message: String) -> Batch {
    Batch {
        query: query.to_owned(),
        hits: Vec::new(),
        truncated: false,
        elapsed: started.elapsed(),
        error: Some(message),
    }
}

fn find_fd_binary() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    ["fd", "fdfind"].into_iter().find_map(|name| {
        dirs.iter()
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_file())
    })
}

fn prune_overlapping_roots(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut unique = Vec::new();
    let mut seen = HashSet::new();
    for path in paths {
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        if seen.insert(canonical.clone()) {
            unique.push((path.clone(), canonical));
        }
    }
    unique
        .iter()
        .enumerate()
        .filter(|(index, (_, candidate))| {
            !unique.iter().enumerate().any(|(other, (_, root))| {
                index != &other
                    && candidate.as_path() != root.as_path()
                    && candidate.starts_with(root)
            })
        })
        .map(|(_, (path, _))| path.clone())
        .collect()
}

fn filtered_hit(path: PathBuf, opts: &Options) -> Option<Hit> {
    let directories_selected = opts.types & TYPE_DIRECTORIES != 0;
    if opts.types != 0 && !directories_selected && type_bit_for_path(&path, false) & opts.types == 0
    {
        return None;
    }
    let is_dir = path.is_dir();
    if opts.types != 0 && type_bit_for_path(&path, is_dir) & opts.types == 0 {
        return None;
    }
    Some(Hit { path, is_dir })
}

fn run_fd(query: &str, opts: &Options, paths: &[PathBuf]) -> Batch {
    let started = Instant::now();
    if paths.is_empty() {
        return fd_error(
            query,
            started,
            "fd requires at least one enabled search path. Add one in Settings → Search paths."
                .to_owned(),
        );
    }
    let existing: Vec<PathBuf> = paths.iter().filter(|path| path.is_dir()).cloned().collect();
    if existing.is_empty() {
        return fd_error(
            query,
            started,
            "None of the enabled search paths exist.".to_owned(),
        );
    }
    let roots = prune_overlapping_roots(&existing);
    let Some(program) = find_fd_binary() else {
        return fd_error(
            query,
            started,
            "fd was not found; install fd or add it to PATH.".to_owned(),
        );
    };

    let mut cmd = Command::new(&program);
    cmd.arg("--fixed-strings")
        .arg("--absolute-path")
        .arg("--print0")
        .arg(if opts.ignore_case {
            "--ignore-case"
        } else {
            "--case-sensitive"
        });
    if !opts.basename {
        cmd.arg("--full-path");
    }
    if opts.types == TYPE_DIRECTORIES {
        cmd.arg("--type").arg("d");
    }
    cmd.arg("--").arg(query);
    for root in &roots {
        cmd.arg(root);
    }
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => return fd_error(query, started, format!("cannot run fd: {err}")),
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return fd_error(query, started, "cannot read fd output".to_owned());
    };
    let mut reader = BufReader::new(stdout);
    let stderr_handle = child.stderr.take().map(|mut stderr| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            text
        })
    });

    let mut hits = Vec::new();
    let mut seen = HashSet::new();
    let mut truncated = false;
    let mut stopped_for_limit = false;
    let mut read_error = None;
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match reader.read_until(0, &mut buffer) {
            Ok(0) => break,
            Ok(_) => {
                if buffer.last() == Some(&0) {
                    buffer.pop();
                }
                if buffer.is_empty() {
                    continue;
                }
                let path = PathBuf::from(String::from_utf8_lossy(&buffer).into_owned());
                if !seen.insert(path.clone()) {
                    continue;
                }
                let Some(hit) = filtered_hit(path, opts) else {
                    continue;
                };
                hits.push(hit);
                if hits.len() >= opts.limit {
                    truncated = true;
                    stopped_for_limit = true;
                    break;
                }
            }
            Err(err) => {
                read_error = Some(format!("cannot read fd output: {err}"));
                break;
            }
        }
    }
    drop(reader);
    if stopped_for_limit {
        let _ = child.kill();
    }
    let status = child.wait();
    let stderr = stderr_handle
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();
    if let Some(err) = read_error {
        return fd_error(query, started, err);
    }
    if !stopped_for_limit {
        let status = match status {
            Ok(status) => status,
            Err(err) => return fd_error(query, started, format!("cannot wait for fd: {err}")),
        };
        match status.code() {
            Some(0) => {}
            code => {
                let stderr = stderr.trim().to_owned();
                return fd_error(
                    query,
                    started,
                    match (code, stderr.is_empty()) {
                        (Some(code), false) => format!("fd exited {code}: {stderr}"),
                        (Some(code), true) => format!("fd exited {code}"),
                        _ => format!("fd terminated by signal: {status}"),
                    },
                );
            }
        }
    }
    Batch {
        query: query.to_owned(),
        hits,
        truncated,
        elapsed: started.elapsed(),
        error: None,
    }
}

fn run_plocate(query: &str, opts: &Options, paths: &[PathBuf]) -> Batch {
    let started = Instant::now();
    // If the scope includes `/`, it covers every path and no root pattern is needed.
    let scoped = !paths.is_empty() && !paths.iter().any(|path| path == Path::new("/"));
    let lower_query = query.to_lowercase();

    let mut hits = Vec::new();
    let mut seen = HashSet::new();
    let mut truncated = false;

    let result = if scoped {
        let mut result = Ok(());
        for root in paths {
            if hits.len() >= opts.limit {
                truncated = true;
                break;
            }
            result = run_plocate_once(
                query,
                &lower_query,
                opts,
                Some(root),
                &mut hits,
                &mut seen,
                &mut truncated,
            );
            if result.is_err() || truncated {
                break;
            }
        }
        result
    } else {
        run_plocate_once(
            query,
            &lower_query,
            opts,
            None,
            &mut hits,
            &mut seen,
            &mut truncated,
        )
    };

    match result {
        Ok(()) => Batch {
            query: query.to_owned(),
            hits,
            truncated,
            elapsed: started.elapsed(),
            error: None,
        },
        Err(message) => Batch {
            query: query.to_owned(),
            hits: Vec::new(),
            truncated: false,
            elapsed: started.elapsed(),
            error: Some(message),
        },
    }
}

/// Runs one plocate query, streaming NUL-delimited paths into `hits` until the
/// limit is reached. When `root` is set, plocate is asked to match both the root
/// and the query in the full path, then the exact prefix and basename semantics
/// are enforced here so scoped searches are not starved by unrelated matches.
#[allow(clippy::too_many_arguments)]
fn run_plocate_once(
    query: &str,
    lower_query: &str,
    opts: &Options,
    root: Option<&Path>,
    hits: &mut Vec<Hit>,
    seen: &mut HashSet<PathBuf>,
    truncated: &mut bool,
) -> Result<(), String> {
    let mut cmd = Command::new("plocate");
    let use_wholename = root.is_some() || !opts.basename;
    cmd.arg(if use_wholename { "-w" } else { "-b" });
    if opts.ignore_case {
        cmd.arg("-i");
    }
    // NUL-delimited so paths containing newlines survive.
    cmd.arg("-0");
    // Type filters run after plocate returns, so let streaming enforce the limit.
    if root.is_none() && opts.types == 0 {
        cmd.arg("--limit").arg(opts.limit.to_string());
    }
    // `--` keeps queries that start with `-` from parsing as flags.
    cmd.arg("--");
    if let Some(root) = root {
        cmd.arg(root.as_os_str());
    }
    cmd.arg(query);
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|err| format!("cannot run plocate: {err}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "cannot read plocate output".to_owned())?;
    let mut reader = BufReader::new(stdout);
    let stderr_handle = child.stderr.take().map(|mut stderr| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            text
        })
    });

    let mut stopped_for_limit = false;
    let mut read_error = None;
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match reader.read_until(0, &mut buffer) {
            Ok(0) => break,
            Ok(_) => {
                if buffer.last() == Some(&0) {
                    buffer.pop();
                }
                if buffer.is_empty() {
                    continue;
                }
                let path = PathBuf::from(String::from_utf8_lossy(&buffer).into_owned());
                if let Some(root) = root
                    && !path.starts_with(root)
                {
                    continue;
                }
                if root.is_some()
                    && opts.basename
                    && !basename_matches(&path, query, lower_query, opts.ignore_case)
                {
                    continue;
                }
                if !seen.insert(path.clone()) {
                    continue;
                }
                let Some(hit) = filtered_hit(path, opts) else {
                    continue;
                };
                hits.push(hit);
                if hits.len() >= opts.limit {
                    *truncated = true;
                    stopped_for_limit = true;
                    break;
                }
            }
            Err(err) => {
                read_error = Some(format!("cannot read plocate output: {err}"));
                break;
            }
        }
    }
    drop(reader);
    if stopped_for_limit {
        let _ = child.kill();
    }
    let status = child.wait();
    let stderr = stderr_handle
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();
    if let Some(err) = read_error {
        return Err(err);
    }
    if stopped_for_limit {
        return Ok(());
    }
    let status = status.map_err(|err| format!("cannot wait for plocate: {err}"))?;
    match status.code() {
        // 1 means "no matches", which is a valid empty result.
        Some(0) | Some(1) => Ok(()),
        code => {
            let stderr = stderr.trim().to_owned();
            Err(match (code, stderr.is_empty()) {
                (Some(code), false) => format!("plocate exited {code}: {stderr}"),
                (Some(code), true) => format!("plocate exited {code}"),
                _ => format!("plocate terminated by signal: {status}"),
            })
        }
    }
}

fn basename_matches(path: &Path, query: &str, lower_query: &str, ignore_case: bool) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    let name = name.to_string_lossy();
    if ignore_case {
        name.to_lowercase().contains(lower_query)
    } else {
        name.contains(query)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;
    use std::time::Duration;

    fn opts(basename: bool, limit: usize) -> Options {
        Options {
            basename,
            ignore_case: true,
            limit,
            types: 0,
            min_query_chars: 3,
            backend: Backend::Plocate,
        }
    }

    fn have_db() -> bool {
        Command::new("plocate")
            .args(["-b", "-l", "1", "--", "a"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok()
    }

    macro_rules! require_db {
        () => {
            if !have_db() {
                eprintln!("skipping: no plocate database available");
                return;
            }
        };
    }

    /// Dispatches a query and waits for the debounced batch.
    fn search(searcher: &mut Searcher, query: &str, options: Options) -> Option<Batch> {
        searcher.request(query, options, &[]);
        for _ in 0..600 {
            if let Some(batch) = searcher.poll() {
                return Some(batch);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        None
    }

    #[test]
    fn finds_a_known_file() {
        require_db!();
        let batch = run_plocate("plocate.db", &opts(true, 100), &[]);
        assert_eq!(batch.error, None);
        assert!(!batch.hits.is_empty(), "expected a hit for plocate.db");
    }

    #[test]
    fn no_matches_is_empty_not_an_error() {
        require_db!();
        let batch = run_plocate("zzqqxx-no-such-file-9931", &opts(true, 100), &[]);
        assert_eq!(
            batch.error, None,
            "exit code 1 must not be reported as an error"
        );
        assert!(batch.hits.is_empty());
        assert!(!batch.truncated);
    }

    #[test]
    fn a_leading_dash_is_not_parsed_as_a_flag() {
        require_db!();
        let batch = run_plocate("-zzqqxx-not-a-flag-4417", &opts(true, 100), &[]);
        assert_eq!(batch.error, None, "`--` should keep a leading dash literal");
    }

    #[test]
    fn limit_caps_results_and_sets_truncated() {
        require_db!();
        let batch = run_plocate("a", &opts(true, 25), &[]);
        assert_eq!(batch.error, None);
        assert!(batch.hits.len() <= 25, "got {} hits", batch.hits.len());
        assert!(batch.truncated, "reaching the cap should set truncated");
    }

    #[test]
    fn a_whole_path_search_widens_the_match_set() {
        require_db!();
        let name = run_plocate("Cargo.toml", &opts(true, 500), &[]);
        let path = run_plocate("Cargo.toml", &opts(false, 500), &[]);
        assert_eq!(name.error, None);
        assert_eq!(path.error, None);
        assert!(path.hits.len() >= name.hits.len());
    }

    #[test]
    fn every_hit_is_an_absolute_path_without_empty_segments() {
        require_db!();
        let batch = run_plocate("rust", &opts(true, 500), &[]);
        for hit in &batch.hits {
            let text = hit.path.to_string_lossy();
            assert!(text.starts_with('/'), "not absolute: {text}");
            assert!(!text.ends_with('/'), "stray trailing slash: {text}");
            assert!(!text.contains("//"), "empty segment: {text}");
        }
    }

    #[test]
    fn nothing_is_dispatched_before_the_debounce_expires() {
        require_db!();
        let mut searcher = Searcher::new();
        searcher.request("Cargo.toml", opts(true, 100), &[]);
        assert!(searcher.is_pending());
        assert!(
            searcher.poll().is_none(),
            "a query must not be dispatched before the debounce expires"
        );
    }

    #[test]
    fn a_dispatched_query_returns_its_hits() {
        require_db!();
        let mut searcher = Searcher::new();
        let batch = search(&mut searcher, "Cargo.toml", opts(true, 100))
            .expect("query should complete within the timeout");
        assert_eq!(batch.error, None);
        assert!(!batch.hits.is_empty());
    }

    #[test]
    fn an_unchanged_query_is_not_respawned() {
        require_db!();
        let mut searcher = Searcher::new();
        assert!(search(&mut searcher, "Cargo.toml", opts(true, 100)).is_some());

        // Same query and options: the second request must be served from the
        // previous dispatch rather than running plocate again.
        searcher.request("Cargo.toml", opts(true, 100), &[]);
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            searcher.poll().is_none(),
            "identical query was re-dispatched"
        );
    }

    #[test]
    fn an_empty_query_is_never_dispatched() {
        require_db!();
        let mut searcher = Searcher::new();
        searcher.request("", opts(true, 100), &[]);
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            searcher.poll().is_none(),
            "an empty query should run nothing"
        );
        assert!(!searcher.is_pending());
    }

    #[test]
    fn a_short_query_is_never_dispatched() {
        let mut searcher = Searcher::new();
        searcher.request("a", opts(true, 100), &[]);
        assert!(searcher.poll().is_none());
        assert!(!searcher.is_pending());
        assert!(searcher.last.is_none());
    }

    #[test]
    fn configured_minimum_query_length_controls_dispatch() {
        let mut searcher = Searcher::new();
        searcher.request("ab", opts(true, 100), &[]);
        assert!(!searcher.is_pending(), "default is 3 characters");

        let mut shorter = opts(true, 100);
        shorter.min_query_chars = 2;
        searcher.request("ab", shorter, &[]);
        assert!(searcher.is_pending(), "2-character queries run at min 2");
        searcher.cancel();
    }

    #[test]
    fn a_newer_query_discards_the_older_result() {
        require_db!();
        let mut searcher = Searcher::new();
        searcher.request("Cargo.toml", opts(true, 100), &[]);
        searcher.request("plocate.db", opts(true, 100), &[]);
        // The latest request is the only one that can land.
        let mut got = None;
        for _ in 0..600 {
            if let Some(batch) = searcher.poll() {
                got = Some(batch);
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let batch = got.expect("latest query should complete");
        assert_eq!(batch.error, None);
        assert!(
            batch
                .hits
                .iter()
                .any(|h| h.path.to_string_lossy().contains("plocate.db"))
        );
    }

    #[test]
    fn only_hits_under_enabled_paths_are_kept() {
        require_db!();
        let anywhere = run_plocate("Cargo.toml", &opts(true, 500), &[]);
        let root = run_plocate("Cargo.toml", &opts(true, 500), &[PathBuf::from("/")]);
        assert_eq!(anywhere.error, None);
        assert_eq!(root.error, None);
        assert_eq!(root.hits.len(), anywhere.hits.len());
        let nowhere = run_plocate(
            "Cargo.toml",
            &opts(true, 500),
            &[PathBuf::from("/definitely-not-a-real-search-root")],
        );
        assert_eq!(nowhere.error, None);
        assert!(nowhere.hits.is_empty());
    }

    #[test]
    fn path_filter_is_applied_before_the_limit() {
        require_db!();
        let all = run_plocate(
            "a",
            &Options {
                basename: true,
                ignore_case: true,
                limit: 5000,
                types: 0,
                min_query_chars: 1,
                backend: Backend::Plocate,
            },
            &[],
        );
        let Some(first) = all.hits.first() else {
            return;
        };
        let Some(root) = all
            .hits
            .iter()
            .skip(1)
            .filter_map(|hit| hit.path.parent())
            .map(|parent| parent.to_path_buf())
            .find(|root| root != Path::new("/") && !first.path.starts_with(root))
        else {
            return;
        };
        let scoped = run_plocate(
            "a",
            &Options {
                basename: true,
                ignore_case: true,
                limit: 1,
                types: 0,
                min_query_chars: 1,
                backend: Backend::Plocate,
            },
            std::slice::from_ref(&root),
        );
        assert_eq!(scoped.error, None);
        assert!(
            !scoped.hits.is_empty(),
            "path filter should run before the result limit (root={})",
            root.display()
        );
        assert!(scoped.hits[0].path.starts_with(&root));
        assert!(scoped.hits.len() <= 1);
        assert!(scoped.truncated);
        assert!(basename_matches(&scoped.hits[0].path, "a", "a", true));
    }

    #[test]
    fn type_filter_keeps_only_selected_categories() {
        require_db!();
        let mut options = opts(true, 500);
        options.types = TYPE_CODE | TYPE_DOCUMENTS;
        let batch = run_plocate("Cargo", &options, &[]);
        assert_eq!(batch.error, None);
        assert!(!batch.hits.is_empty());
        for hit in &batch.hits {
            let bit = type_bit_for_path(&hit.path, hit.is_dir);
            assert!(
                bit & options.types != 0,
                "unexpected hit: {}",
                hit.path.display()
            );
        }
    }

    #[test]
    fn directory_filter_keeps_only_folders() {
        assert_eq!(
            type_bit_for_path(Path::new("/home/me/src"), true),
            TYPE_DIRECTORIES
        );
        assert_eq!(
            type_bit_for_path(Path::new("/home/me/src/main.rs"), false),
            TYPE_CODE
        );

        require_db!();
        let mut options = opts(true, 200);
        options.types = TYPE_DIRECTORIES;
        let batch = run_plocate("src", &options, &[]);
        assert_eq!(batch.error, None);
        assert!(!batch.hits.is_empty(), "expected directories named src");
        assert!(batch.hits.iter().all(|hit| hit.is_dir));
    }

    fn have_fd() -> bool {
        find_fd_binary().is_some()
    }

    fn temp_fd_dir(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "plocatething-fd-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn fd_opts(basename: bool) -> Options {
        Options {
            basename,
            ignore_case: true,
            limit: 100,
            types: 0,
            min_query_chars: 1,
            backend: Backend::Fd,
        }
    }

    #[test]
    fn fd_requires_at_least_one_search_path() {
        let batch = run_fd("needle", &fd_opts(true), &[]);
        assert!(batch.hits.is_empty());
        assert!(
            batch
                .error
                .as_deref()
                .is_some_and(|err| err.contains("search path"))
        );
    }

    #[test]
    fn fd_finds_files_under_enabled_paths() {
        if !have_fd() {
            return;
        }
        let root = temp_fd_dir("basic");
        std::fs::write(root.join("Needle.txt"), "x").unwrap();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub").join("needle-dir.txt"), "x").unwrap();
        std::fs::write(root.join(".needle-hidden"), "x").unwrap();

        let batch = run_fd("needle", &fd_opts(true), std::slice::from_ref(&root));
        assert_eq!(batch.error, None);
        assert_eq!(batch.hits.len(), 2);
        assert!(batch.hits.iter().all(|hit| hit.path.is_absolute()));
        assert!(
            batch
                .hits
                .iter()
                .any(|hit| hit.path.ends_with("Needle.txt"))
        );
        assert!(
            batch
                .hits
                .iter()
                .any(|hit| hit.path.ends_with("needle-dir.txt"))
        );
        assert!(
            batch
                .hits
                .iter()
                .all(|hit| !hit.path.ends_with(".needle-hidden")),
            "fd respects its default hidden-file behavior"
        );

        let mut folders = fd_opts(true);
        folders.types = TYPE_DIRECTORIES;
        let dir_batch = run_fd("sub", &folders, std::slice::from_ref(&root));
        assert_eq!(dir_batch.error, None);
        assert!(!dir_batch.hits.is_empty());
        assert!(dir_batch.hits.iter().all(|hit| hit.is_dir));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn fd_respects_case_and_full_path_modes() {
        if !have_fd() {
            return;
        }
        let root = temp_fd_dir("modes");
        std::fs::create_dir_all(root.join("AlphaDir")).unwrap();
        std::fs::write(root.join("AlphaDir").join("plain.txt"), "x").unwrap();

        let mut case_sensitive = fd_opts(true);
        case_sensitive.ignore_case = false;
        let batch = run_fd("alpha", &case_sensitive, std::slice::from_ref(&root));
        assert_eq!(batch.error, None);
        assert!(batch.hits.is_empty());

        let full = run_fd("AlphaDir", &fd_opts(false), std::slice::from_ref(&root));
        assert_eq!(full.error, None);
        assert!(!full.hits.is_empty());
        assert!(full.hits.iter().all(|hit| hit.path.starts_with(&root)));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn fd_limit_stops_early_and_marks_truncated() {
        if !have_fd() {
            return;
        }
        let root = temp_fd_dir("limit");
        for i in 0..20 {
            std::fs::write(root.join(format!("needle-{i:02}.txt")), "x").unwrap();
        }
        let mut options = fd_opts(true);
        options.limit = 5;
        let batch = run_fd("needle", &options, std::slice::from_ref(&root));
        assert_eq!(batch.error, None);
        assert_eq!(batch.hits.len(), 5);
        assert!(batch.truncated);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn searcher_dispatches_fd_backend() {
        if !have_fd() {
            return;
        }
        let root = temp_fd_dir("dispatch");
        std::fs::write(root.join("needle.txt"), "x").unwrap();
        let mut searcher = Searcher::new();
        searcher.request("needle", fd_opts(true), std::slice::from_ref(&root));
        let mut batch = None;
        for _ in 0..600 {
            if let Some(landed) = searcher.poll() {
                batch = Some(landed);
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let batch = batch.expect("fd search should finish");
        assert_eq!(batch.error, None);
        assert_eq!(batch.hits.len(), 1);
        assert!(batch.hits[0].path.ends_with("needle.txt"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn defaults_are_sensible() {
        let options = Options::default();
        assert!(
            options.basename,
            "filename-only search is the useful default"
        );
        assert!(
            options.ignore_case,
            "case-insensitive is the useful default"
        );
        assert!(
            (50..=20_000).contains(&options.limit),
            "the UI range must accept the default"
        );
        assert_eq!(options.min_query_chars, 3);
    }
}
