use std::borrow::Cow;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rune::color::hex;
use rune::{
    Align, AppSpec, Color, ColorScheme, Cursor, Cx, El, Key, KeyEvent, Latest, PointerPress,
    ScrollSpec, TextEdit, TextStyle, Tx, col, el, row, text,
};
use rune_kit::{
    Button, ButtonVariant, Cell, Checkbox, Dialog, Kit, Menu, MenuItem, NumberField,
    NumberFieldState, PaletteSeed, Placement, SegmentedControl, Slider, Table, TableColumn,
    TableState, TextInput, context_menu, popover, root,
};

use crate::search::{
    Backend, Hit, Options, Searcher, TYPE_ARCHIVES, TYPE_AUDIO, TYPE_CODE, TYPE_DIRECTORIES,
    TYPE_DOCUMENTS, TYPE_IMAGES, TYPE_VIDEO,
};

const BADGE_WIDTH: f32 = 44.0;
const BADGE_HEIGHT: f32 = 18.0;
const MIN_LIMIT: usize = 50;
const MAX_LIMIT: usize = 20_000;
const MIN_QUERY_CHARS: usize = 1;
const MAX_QUERY_CHARS: usize = 10;
const TABLE_KEY: &str = "results-table";
const SEARCH_KEY: &str = "search";
const COPY_FEEDBACK_SECS: f64 = 2.0;
const MAX_HISTORY: usize = 12;
const DB_PATH: &str = "/var/lib/plocate/plocate.db";
const MIN_SCALE: f32 = 0.75;
const MAX_SCALE: f32 = 2.0;
const SCALE_STEP: f32 = 0.05;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemePref {
    System,
    Dark,
    Light,
}

impl ThemePref {
    fn from_index(index: usize) -> Self {
        match index {
            1 => Self::Dark,
            2 => Self::Light,
            _ => Self::System,
        }
    }

    fn index(self) -> usize {
        match self {
            Self::System => 0,
            Self::Dark => 1,
            Self::Light => 2,
        }
    }

    fn color_scheme(self) -> ColorScheme {
        match self {
            Self::System => ColorScheme::System,
            Self::Dark => ColorScheme::Dark,
            Self::Light => ColorScheme::Light,
        }
    }

    fn is_dark(self, system_dark: bool) -> bool {
        match self {
            Self::System => system_dark,
            Self::Dark => true,
            Self::Light => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsSection {
    Appearance,
    Search,
    SearchPaths,
    Columns,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ColumnKind {
    Name,
    Type,
    Location,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchPath {
    path: PathBuf,
    enabled: bool,
}

struct UpdateOutcome {
    ok: bool,
    message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchScope {
    pub name: String,
    pub paths: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq)]
struct DbStatus {
    modified: Option<SystemTime>,
    next_update: Option<String>,
}

#[derive(Clone, Debug)]
struct FileProperties {
    path: PathBuf,
    name: String,
    kind: String,
    size: Option<u64>,
    modified: Option<SystemTime>,
    permissions: String,
    error: Option<String>,
}

fn make_kit(dark: bool) -> Kit {
    let (bg, fg, accent) = if dark {
        ("#121316", "#E5E8EE", "#80B4FF")
    } else {
        ("#F2F3F5", "#1F2328", "#2F6FEB")
    };
    Kit::from_palette(PaletteSeed {
        bg: hex(bg).expect("valid bg colour"),
        fg: hex(fg).expect("valid fg colour"),
        accent: hex(accent).expect("valid accent colour"),
    })
}

/// A row context menu anchored at the secondary-press position.
#[derive(Clone, Copy, Debug)]
struct RowMenu {
    index: usize,
    at: PointerPress,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InfoDialog {
    Shortcuts,
    About,
}

/// Side effect requested by a row action; recorded for headless tests.
#[derive(Clone, Debug, PartialEq)]
enum Action {
    Open(PathBuf),
    Reveal(PathBuf),
    OpenTerminal(PathBuf),
    Copy(PathBuf),
    Quit,
}

pub struct State {
    pub query: TextEdit,
    pub opts: Options,
    pub limit_field: NumberFieldState,
    pub min_chars_field: NumberFieldState,
    pub hits: Vec<Hit>,
    pub table: TableState,
    searcher: Searcher,
    menu: Option<RowMenu>,
    file_menu_open: bool,
    help_menu_open: bool,
    info_dialog: Option<InfoDialog>,
    settings_open: bool,
    pub ui_scale: f32,
    pub theme: ThemePref,
    pub show_name: bool,
    pub show_type: bool,
    pub show_location: bool,
    pub show_suggestions: bool,
    pub search_paths: Vec<SearchPath>,
    pub path_input: TextEdit,
    path_error: Option<String>,
    recent_searches: Vec<String>,
    pub scopes: Vec<SearchScope>,
    active_scope: Option<String>,
    scope_input: TextEdit,
    scope_error: Option<String>,
    folder_scope: Option<PathBuf>,
    history_menu_open: bool,
    scope_menu_open: bool,
    suggestions_dismissed: bool,
    properties: Option<FileProperties>,
    status_probe: Latest<DbStatus>,
    db_status: Option<DbStatus>,
    updater: Latest<UpdateOutcome>,
    updating: bool,
    update_message: Option<String>,
    update_error: Option<String>,
    settings_section: SettingsSection,
    settings_return_key: String,
    info_return_key: String,
    settings_path: Option<PathBuf>,
    settings_dirty: bool,
    settings_save_due: Option<f64>,
    pub error: Option<String>,
    pub last_ms: u128,
    pub truncated: bool,
    now: f64,
    copy_feedback_until: Option<f64>,
    copy_feedback_text: &'static str,
    focus_search_once: bool,
    last_action: Option<Action>,
    /// Disabled by tests so Open/Reveal do not launch external applications.
    shell_actions: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            query: TextEdit::default(),
            opts: Options::default(),
            limit_field: NumberFieldState::new(Some(Options::default().limit as f64)),
            min_chars_field: NumberFieldState::new(Some(Options::default().min_query_chars as f64)),
            hits: Vec::new(),
            table: TableState::new().key(TABLE_KEY),
            searcher: Searcher::new(),
            menu: None,
            file_menu_open: false,
            help_menu_open: false,
            info_dialog: None,
            settings_open: false,
            ui_scale: 1.0,
            theme: ThemePref::System,
            show_name: true,
            show_type: true,
            show_location: true,
            show_suggestions: false,
            search_paths: Vec::new(),
            path_input: TextEdit::default(),
            path_error: None,
            recent_searches: Vec::new(),
            scopes: Vec::new(),
            active_scope: None,
            scope_input: TextEdit::default(),
            scope_error: None,
            folder_scope: None,
            history_menu_open: false,
            scope_menu_open: false,
            suggestions_dismissed: false,
            properties: None,
            status_probe: Latest::default(),
            db_status: None,
            updater: Latest::default(),
            updating: false,
            update_message: None,
            update_error: None,
            settings_section: SettingsSection::Appearance,
            settings_return_key: "file-button".to_owned(),
            info_return_key: "help-button".to_owned(),
            settings_path: None,
            settings_dirty: false,
            settings_save_due: None,
            error: None,
            last_ms: 0,
            truncated: false,
            now: 0.0,
            copy_feedback_until: None,
            copy_feedback_text: "",
            focus_search_once: true,
            last_action: None,
            shell_actions: true,
        }
    }
}

impl State {
    /// Loads persisted settings from the user's XDG config directory, falling back
    /// to defaults when no file exists yet.
    pub fn load() -> Self {
        match default_settings_path() {
            Some(path) => Self::load_from_path(path),
            None => Self::default(),
        }
    }

    fn load_from_path(path: PathBuf) -> Self {
        let mut state = Self {
            settings_path: Some(path.clone()),
            ..Self::default()
        };
        if let Ok(text) = std::fs::read_to_string(&path) {
            state.apply_settings(&text);
        }
        state
    }

    fn apply_settings(&mut self, text: &str) {
        let mut limit = self.opts.limit;
        let mut min_query_chars = self.opts.min_query_chars;
        let mut backend = self.opts.backend;
        let mut loaded_scale = self.ui_scale;
        let mut active_scope: Option<String> = None;
        let mut pending_scope: Option<SearchScope> = None;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "version" => {}
                "theme" => {
                    self.theme = match value.to_ascii_lowercase().as_str() {
                        "dark" => ThemePref::Dark,
                        "light" => ThemePref::Light,
                        _ => ThemePref::System,
                    };
                }
                "scale" => {
                    if let Ok(scale) = value.parse::<f32>()
                        && scale.is_finite()
                    {
                        loaded_scale = scale;
                    }
                }
                "backend" => {
                    backend = Backend::from_setting(value).unwrap_or(self.opts.backend);
                }
                "basename" => self.opts.basename = parse_bool(value).unwrap_or(self.opts.basename),
                "ignore_case" => {
                    self.opts.ignore_case = parse_bool(value).unwrap_or(self.opts.ignore_case)
                }
                "limit" => {
                    if let Ok(parsed) = value.parse::<usize>() {
                        limit = parsed.clamp(MIN_LIMIT, MAX_LIMIT);
                    }
                }
                "min_query_chars" => {
                    if let Ok(parsed) = value.parse::<usize>() {
                        min_query_chars = parsed.clamp(MIN_QUERY_CHARS, MAX_QUERY_CHARS);
                    }
                }
                "type_filters" => {
                    if let Ok(mask) = value.parse::<u8>() {
                        self.opts.types = mask;
                    }
                }
                "column_width" => {
                    if let Some((col, width)) = value.split_once(':')
                        && let Ok(width) = width.parse::<f32>()
                        && width.is_finite()
                        && width > 0.0
                    {
                        self.table.set_column_width(col, width);
                    }
                }
                "scope" => {
                    if let Some(scope) = pending_scope.take()
                        && !scope.paths.is_empty()
                    {
                        self.scopes.push(scope);
                    }
                    if !value.is_empty() {
                        pending_scope = Some(SearchScope {
                            name: value.to_owned(),
                            paths: Vec::new(),
                        });
                    }
                }
                "scope_path" => {
                    if let Some(scope) = pending_scope.as_mut()
                        && !value.is_empty()
                    {
                        scope.paths.push(PathBuf::from(value));
                    }
                }
                "active_scope" => active_scope = Some(value.to_owned()),
                "search_history" => {
                    if !value.is_empty() && self.recent_searches.len() < MAX_HISTORY {
                        self.recent_searches.push(value.to_owned());
                    }
                }
                "show_name" => self.show_name = parse_bool(value).unwrap_or(self.show_name),
                "show_type" => self.show_type = parse_bool(value).unwrap_or(self.show_type),
                "show_location" => {
                    self.show_location = parse_bool(value).unwrap_or(self.show_location)
                }
                "show_suggestions" => {
                    self.show_suggestions = parse_bool(value).unwrap_or(self.show_suggestions)
                }
                "search_path" => {
                    if let Some((flag, path)) = value.split_once(':')
                        && !path.is_empty()
                    {
                        self.search_paths.push(SearchPath {
                            path: PathBuf::from(path),
                            enabled: flag != "0",
                        });
                    }
                }
                _ => {}
            }
        }
        if let Some(scope) = pending_scope.take()
            && !scope.paths.is_empty()
        {
            self.scopes.push(scope);
        }
        if let Some(name) = active_scope
            && self.scopes.iter().any(|scope| scope.name == name)
        {
            self.active_scope = Some(name);
        }
        self.ui_scale = loaded_scale.clamp(MIN_SCALE, MAX_SCALE);
        self.opts.limit = limit;
        self.limit_field = NumberFieldState::new(Some(limit as f64));
        self.opts.min_query_chars = min_query_chars;
        self.min_chars_field = NumberFieldState::new(Some(min_query_chars as f64));
        self.opts.backend = backend;
        if self.visible_column_count() == 0 {
            self.show_name = true;
        }
    }

    fn mark_settings_dirty(&mut self) {
        self.settings_dirty = true;
        self.settings_save_due = None;
    }

    fn save_settings(&self) {
        let Some(path) = &self.settings_path else {
            return;
        };
        use std::fmt::Write as _;
        let mut out = String::new();
        let _ = writeln!(out, "version=1");
        let theme = match self.theme {
            ThemePref::System => "system",
            ThemePref::Dark => "dark",
            ThemePref::Light => "light",
        };
        let _ = writeln!(out, "theme={theme}");
        let _ = writeln!(out, "scale={:.4}", self.ui_scale);
        let _ = writeln!(out, "backend={}", self.opts.backend.as_setting());
        let _ = writeln!(out, "basename={}", self.opts.basename);
        let _ = writeln!(out, "ignore_case={}", self.opts.ignore_case);
        let _ = writeln!(out, "limit={}", self.opts.limit);
        let _ = writeln!(out, "min_query_chars={}", self.opts.min_query_chars);
        let _ = writeln!(out, "type_filters={}", self.opts.types);
        for column in ["name", "type", "location"] {
            if let Some(width) = self.table.column_width(column) {
                let _ = writeln!(out, "column_width={column}:{width:.2}");
            }
        }
        let _ = writeln!(out, "show_name={}", self.show_name);
        let _ = writeln!(out, "show_type={}", self.show_type);
        let _ = writeln!(out, "show_location={}", self.show_location);
        let _ = writeln!(out, "show_suggestions={}", self.show_suggestions);
        for entry in &self.search_paths {
            let _ = writeln!(
                out,
                "search_path={}:{}",
                u8::from(entry.enabled),
                entry.path.display()
            );
        }
        for scope in &self.scopes {
            let _ = writeln!(out, "scope={}", scope.name);
            for entry in &scope.paths {
                let _ = writeln!(out, "scope_path={}", entry.display());
            }
        }
        if let Some(active) = &self.active_scope {
            let _ = writeln!(out, "active_scope={active}");
        }
        for query in &self.recent_searches {
            let _ = writeln!(out, "search_history={query}");
        }
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("settings");
        let tmp = path.with_file_name(format!("{file_name}.tmp"));
        if std::fs::write(&tmp, out).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }

    /// Writes any pending settings immediately (called on window close).
    pub fn flush_settings(&mut self) {
        if self.settings_dirty {
            self.save_settings();
            self.settings_dirty = false;
            self.settings_save_due = None;
        }
    }

    /// The query is too broad to be worth running (and is slow).
    fn query_too_short(&self, query: &str) -> bool {
        query.trim().chars().count() < self.opts.min_query_chars
    }

    fn active_paths(&self) -> Vec<PathBuf> {
        if let Some(folder) = &self.folder_scope {
            return vec![folder.clone()];
        }
        self.search_paths
            .iter()
            .filter(|entry| entry.enabled)
            .map(|entry| entry.path.clone())
            .collect()
    }

    fn on_query_changed(&mut self) {
        self.error = None;
        self.copy_feedback_until = None;
        self.suggestions_dismissed = false;
        let paths = self.active_paths();
        self.searcher.request(&self.query.text, self.opts, &paths);
        if self.query_too_short(&self.query.text) {
            self.hits.clear();
            self.truncated = false;
            self.table.reset_selection();
        }
    }

    fn resubmit(&mut self) {
        self.error = None;
        let paths = self.active_paths();
        self.searcher.request(&self.query.text, self.opts, &paths);
        if self.query_too_short(&self.query.text) {
            self.hits.clear();
            self.truncated = false;
            self.table.reset_selection();
        }
    }

    fn toggle_search_path(&mut self, index: usize) {
        if let Some(entry) = self.search_paths.get_mut(index) {
            entry.enabled = !entry.enabled;
            self.active_scope = None;
            self.folder_scope = None;
            self.mark_settings_dirty();
            self.resubmit();
        }
    }

    fn add_search_path(&mut self) {
        match normalize_search_path(&self.path_input.text) {
            Ok(path) => {
                if self.search_paths.iter().any(|entry| entry.path == path) {
                    self.path_error = Some("That folder is already in the list.".to_owned());
                    return;
                }
                self.search_paths.push(SearchPath {
                    path,
                    enabled: true,
                });
                self.active_scope = None;
                self.folder_scope = None;
                self.path_input.replace_text("");
                self.path_error = None;
                self.mark_settings_dirty();
                self.resubmit();
            }
            Err(err) => self.path_error = Some(err),
        }
    }

    fn remove_search_path(&mut self, index: usize) {
        if index < self.search_paths.len() {
            self.search_paths.remove(index);
            self.active_scope = None;
            self.folder_scope = None;
            self.path_error = None;
            self.mark_settings_dirty();
            self.resubmit();
        }
    }

    fn save_scope(&mut self) {
        let name = self.scope_input.text.trim().to_owned();
        if name.is_empty() {
            self.scope_error = Some("Enter a scope name.".to_owned());
            return;
        }
        if self
            .scopes
            .iter()
            .any(|scope| scope.name.eq_ignore_ascii_case(&name))
        {
            self.scope_error = Some("A scope with that name already exists.".to_owned());
            return;
        }
        let paths: Vec<PathBuf> = self
            .search_paths
            .iter()
            .filter(|entry| entry.enabled)
            .map(|entry| entry.path.clone())
            .collect();
        if paths.is_empty() {
            self.scope_error = Some("Enable at least one search path first.".to_owned());
            return;
        }
        self.scopes.push(SearchScope {
            name: name.clone(),
            paths,
        });
        self.scope_input.replace_text("");
        self.scope_error = None;
        self.active_scope = Some(name);
        self.mark_settings_dirty();
    }

    fn apply_scope(&mut self, index: usize) {
        let Some(scope) = self.scopes.get(index).cloned() else {
            return;
        };
        self.search_paths = scope
            .paths
            .iter()
            .map(|path| SearchPath {
                path: path.clone(),
                enabled: true,
            })
            .collect();
        self.active_scope = Some(scope.name);
        self.path_error = None;
        self.folder_scope = None;
        self.scope_menu_open = false;
        self.mark_settings_dirty();
        self.resubmit();
    }

    fn apply_scope_all(&mut self) {
        self.search_paths.clear();
        self.active_scope = None;
        self.folder_scope = None;
        self.path_error = None;
        self.scope_menu_open = false;
        self.mark_settings_dirty();
        self.resubmit();
    }

    fn remove_scope(&mut self, index: usize) {
        if index < self.scopes.len() {
            let removed = self.scopes.remove(index);
            if self.active_scope.as_deref() == Some(removed.name.as_str()) {
                self.active_scope = None;
            }
            self.scope_error = None;
            self.mark_settings_dirty();
        }
    }

    fn scope_label(&self) -> String {
        if let Some(folder) = &self.folder_scope {
            let name = folder
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| folder.display().to_string());
            format!("Folder: {name}")
        } else if let Some(name) = &self.active_scope {
            name.clone()
        } else if self.active_paths().is_empty() {
            "All".to_owned()
        } else {
            "Custom".to_owned()
        }
    }

    fn clear_folder_scope(&mut self) {
        if self.folder_scope.take().is_some() {
            self.scope_menu_open = false;
            self.resubmit();
        }
    }

    fn search_within_folder(&mut self, index: usize) {
        let Some(hit) = self.hits.get(index) else {
            return;
        };
        let folder = search_folder_for_hit(hit);
        self.menu = None;
        self.folder_scope = Some(folder);
        self.scope_menu_open = false;
        self.resubmit();
    }

    fn add_folder_to_search_paths(&mut self, index: usize) {
        let Some(hit) = self.hits.get(index) else {
            return;
        };
        let folder = search_folder_for_hit(hit);
        self.menu = None;
        if let Some(entry) = self
            .search_paths
            .iter_mut()
            .find(|entry| entry.path == folder)
        {
            entry.enabled = true;
        } else {
            self.search_paths.push(SearchPath {
                path: folder,
                enabled: true,
            });
        }
        self.active_scope = None;
        self.folder_scope = None;
        self.path_error = None;
        self.mark_settings_dirty();
        self.resubmit();
    }

    fn remember_search(&mut self, query: &str) {
        let query = query.trim();
        if query.chars().count() < self.opts.min_query_chars {
            return;
        }
        let before = self.recent_searches.clone();
        if let Some(position) = self.recent_searches.iter().position(|entry| entry == query) {
            self.recent_searches.remove(position);
        }
        self.recent_searches.insert(0, query.to_owned());
        self.recent_searches.truncate(MAX_HISTORY);
        if self.recent_searches != before {
            self.mark_settings_dirty();
        }
    }

    fn suggestions(&self) -> Vec<String> {
        let query = self.query.text.trim();
        if !self.show_suggestions
            || self.suggestions_dismissed
            || query.is_empty()
            || self.settings_open
            || self.properties.is_some()
            || self.file_menu_open
            || self.help_menu_open
            || self.info_dialog.is_some()
            || self.history_menu_open
            || self.scope_menu_open
            || self.menu.is_some()
        {
            return Vec::new();
        }
        let lower = query.to_lowercase();
        let mut out = Vec::new();
        for entry in &self.recent_searches {
            if entry.to_lowercase().starts_with(&lower) {
                push_suggestion(&mut out, entry.clone(), &lower);
            }
        }
        for entry in &self.recent_searches {
            if entry.to_lowercase().contains(&lower) {
                push_suggestion(&mut out, entry.clone(), &lower);
            }
        }
        let mut dirs = Vec::new();
        for hit in &self.hits {
            if out.len() >= 5 {
                break;
            }
            let mut parent = hit.path.parent();
            while let Some(dir) = parent {
                if let Some(text) = dir.to_str() {
                    let lower_dir = text.to_lowercase();
                    let name_matches = dir
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.to_lowercase().starts_with(&lower));
                    if text.len() > query.len() && (lower_dir.starts_with(&lower) || name_matches) {
                        let suffix = if text == "/" {
                            "/".to_owned()
                        } else {
                            format!("{}/", text.trim_end_matches('/'))
                        };
                        dirs.push(suffix);
                    }
                }
                parent = dir.parent();
            }
        }
        dirs.sort();
        dirs.dedup();
        dirs.sort_by_key(|dir| dir.len());
        for dir in dirs {
            if out.len() >= 5 {
                break;
            }
            push_suggestion(&mut out, dir, &lower);
        }
        out
    }

    fn apply_suggestion(&mut self, suggestion: &str) {
        self.query.replace_text(suggestion);
        let end = self.query.text.len();
        self.query.set_selection(end, end);
        self.on_query_changed();
    }

    fn open_properties(&mut self, index: usize) {
        self.menu = None;
        let Some(hit) = self.hits.get(index) else {
            return;
        };
        let path = hit.path.clone();
        let mut properties = FileProperties {
            path: path.clone(),
            name: display_name(hit),
            kind: type_label(hit),
            size: None,
            modified: None,
            permissions: "—".to_owned(),
            error: None,
        };
        match std::fs::metadata(&path) {
            Ok(meta) => {
                if meta.is_dir() {
                    properties.kind = "folder".to_owned();
                } else {
                    properties.size = Some(meta.len());
                }
                properties.modified = meta.modified().ok();
                properties.permissions = format_permissions(&meta);
            }
            Err(err) => properties.error = Some(err.to_string()),
        }
        self.properties = Some(properties);
    }

    fn probe_db_status(&mut self) {
        self.status_probe.request((), |_| probe_db_status());
    }

    fn start_database_update(&mut self) {
        if self.updating {
            return;
        }
        self.updating = true;
        self.update_message = None;
        self.update_error = None;
        self.updater.request((), |_| run_updatedb());
    }

    fn finish_database_update(&mut self, outcome: UpdateOutcome) {
        self.updating = false;
        self.probe_db_status();
        if outcome.ok {
            self.update_error = None;
            self.update_message = Some(outcome.message);
            if !self.query.text.trim().is_empty() && !self.query_too_short(&self.query.text) {
                self.resubmit();
            }
        } else {
            self.update_message = None;
            self.update_error = Some(outcome.message);
        }
    }

    fn visible_column_count(&self) -> usize {
        usize::from(self.show_name) + usize::from(self.show_type) + usize::from(self.show_location)
    }

    fn column_visible(&self, column: ColumnKind) -> bool {
        match column {
            ColumnKind::Name => self.show_name,
            ColumnKind::Type => self.show_type,
            ColumnKind::Location => self.show_location,
        }
    }

    fn toggle_column(&mut self, column: ColumnKind) {
        let current = self.column_visible(column);
        if current && self.visible_column_count() <= 1 {
            return;
        }
        match column {
            ColumnKind::Name => self.show_name = !self.show_name,
            ColumnKind::Type => self.show_type = !self.show_type,
            ColumnKind::Location => self.show_location = !self.show_location,
        }
        self.mark_settings_dirty();
    }

    fn set_theme(&mut self, index: usize, tx: &mut Tx) {
        let theme = ThemePref::from_index(index);
        if self.theme != theme {
            self.theme = theme;
            self.mark_settings_dirty();
        }
        tx.set_color_scheme(self.theme.color_scheme());
    }

    fn focus_search(&mut self, tx: &mut Tx) {
        self.settings_open = false;
        self.info_dialog = None;
        self.menu = None;
        let end = self.query.text.len();
        self.query.set_selection(0, end);
        tx.focus(SEARCH_KEY, false);
    }

    fn toggle_settings(&mut self, tx: &mut Tx) {
        if self.settings_open {
            self.close_settings(tx);
        } else {
            let return_key = if self.query.focused {
                SEARCH_KEY
            } else {
                "file-button"
            };
            self.open_settings_from(return_key);
        }
    }

    fn clear_query(&mut self, tx: &mut Tx) {
        self.query.replace_text("");
        self.hits.clear();
        self.truncated = false;
        self.error = None;
        self.copy_feedback_until = None;
        self.suggestions_dismissed = false;
        self.searcher.cancel();
        self.table.reset_selection();
        tx.focus(SEARCH_KEY, false);
    }

    fn selected_index(&self) -> Option<usize> {
        self.table.selected().find_map(parse_hit_id)
    }

    fn set_selection(&mut self, index: usize, tx: &mut Tx) {
        self.table.reveal(hit_id(index), tx);
    }

    fn move_selection(&mut self, delta: isize, tx: &mut Tx) {
        if self.hits.is_empty() {
            self.table.reset_selection();
            return;
        }
        let last = self.hits.len() - 1;
        let next = match self.selected_index() {
            Some(current) => (current as isize + delta).clamp(0, last as isize) as usize,
            None => 0,
        };
        self.set_selection(next, tx);
    }

    fn select_first(&mut self, tx: &mut Tx) {
        if !self.hits.is_empty() {
            self.set_selection(0, tx);
        }
    }

    fn select_last(&mut self, tx: &mut Tx) {
        if !self.hits.is_empty() {
            self.set_selection(self.hits.len() - 1, tx);
        }
    }

    fn open(&mut self, index: usize, tx: &mut Tx) {
        let Some(hit) = self.hits.get(index) else {
            return;
        };
        let path = hit.path.clone();
        self.last_action = Some(Action::Open(path.clone()));
        if self.shell_actions
            && let Err(err) = tx.open_path(&path)
        {
            self.error = Some(format!("cannot open {}: {err}", path.display()));
        }
    }

    fn reveal(&mut self, index: usize, tx: &mut Tx) {
        let Some(hit) = self.hits.get(index) else {
            return;
        };
        let path = hit.path.clone();
        self.last_action = Some(Action::Reveal(path.clone()));
        if self.shell_actions
            && let Err(err) = tx.reveal_path(&path)
        {
            self.error = Some(format!("cannot reveal {}: {err}", path.display()));
        }
    }

    fn copy_path(&mut self, index: usize, tx: &mut Tx) {
        let Some(hit) = self.hits.get(index) else {
            return;
        };
        let path = hit.path.clone();
        let text = path.display().to_string();
        self.last_action = Some(Action::Copy(path));
        tx.copy(text);
        self.show_copy_feedback("Copied path", tx);
    }

    fn copy_parent_path(&mut self, index: usize, tx: &mut Tx) {
        let Some(hit) = self.hits.get(index) else {
            return;
        };
        let parent = parent_folder_for_hit(hit);
        tx.copy(parent.display().to_string());
        self.last_action = Some(Action::Copy(parent));
        self.show_copy_feedback("Copied parent folder path", tx);
    }

    fn show_copy_feedback(&mut self, message: &'static str, tx: &mut Tx) {
        self.copy_feedback_text = message;
        self.copy_feedback_until = Some(self.now + COPY_FEEDBACK_SECS);
        tx.wake_after(Duration::from_secs(2));
    }

    fn open_parent_in_terminal(&mut self, index: usize) {
        let Some(hit) = self.hits.get(index) else {
            return;
        };
        let parent = parent_folder_for_hit(hit);
        self.menu = None;
        self.last_action = Some(Action::OpenTerminal(parent.clone()));
        if self.shell_actions
            && let Err(err) = launch_terminal_in(&parent)
        {
            self.error = Some(format!(
                "cannot open terminal for {}: {err}",
                parent.display()
            ));
        }
    }

    fn copy_selected(&mut self, tx: &mut Tx) -> bool {
        let Some(index) = self.selected_index() else {
            return false;
        };
        self.copy_path(index, tx);
        true
    }

    fn open_settings_from(&mut self, return_key: &str) {
        self.settings_return_key = return_key.to_owned();
        self.file_menu_open = false;
        self.help_menu_open = false;
        self.info_dialog = None;
        self.settings_open = true;
        self.probe_db_status();
    }

    fn open_settings_section_from(&mut self, section: SettingsSection, return_key: &str) {
        self.settings_section = section;
        self.open_settings_from(return_key);
    }

    fn close_settings(&mut self, tx: &mut Tx) {
        let return_key = self.settings_return_key.clone();
        self.settings_open = false;
        tx.focus(return_key, false);
    }

    fn set_scale(&mut self, scale: f32) {
        let snapped = (scale / SCALE_STEP).round() * SCALE_STEP;
        let next = snapped.clamp(MIN_SCALE, MAX_SCALE);
        if (next - self.ui_scale).abs() > 1e-4 {
            self.ui_scale = next;
            self.mark_settings_dirty();
        }
    }

    fn reset_scale(&mut self) {
        if (self.ui_scale - 1.0).abs() > 1e-4 {
            self.ui_scale = 1.0;
            self.mark_settings_dirty();
        }
    }

    fn adjust_scale(&mut self, delta: f32) {
        self.set_scale(self.ui_scale + delta);
    }

    fn set_limit(&mut self, value: usize) {
        let limit = value.clamp(MIN_LIMIT, MAX_LIMIT);
        if self.opts.limit != limit {
            self.opts.limit = limit;
            self.mark_settings_dirty();
            self.resubmit();
        }
    }

    fn set_backend(&mut self, backend: Backend) {
        if self.opts.backend != backend {
            self.opts.backend = backend;
            self.error = None;
            self.mark_settings_dirty();
            self.resubmit();
        }
    }

    fn set_min_query_chars(&mut self, value: usize) {
        let value = value.clamp(MIN_QUERY_CHARS, MAX_QUERY_CHARS);
        if self.opts.min_query_chars != value {
            self.opts.min_query_chars = value;
            self.mark_settings_dirty();
            self.resubmit();
        }
    }

    fn status_text(&self) -> String {
        if self
            .copy_feedback_until
            .is_some_and(|until| self.now < until)
        {
            return self.copy_feedback_text.to_owned();
        }
        if self.error.is_some() {
            return String::new();
        }
        if self.query.text.trim().is_empty() {
            "Type to search your files.".to_owned()
        } else if self.query_too_short(&self.query.text) {
            let min = self.opts.min_query_chars;
            format!(
                "Type at least {min} character{} to search.",
                if min == 1 { "" } else { "s" }
            )
        } else if self.searcher.is_pending() {
            "Searching…".to_owned()
        } else if self.hits.is_empty() {
            format!("No matches for “{}”", self.query.text)
        } else if self.truncated {
            format!(
                "{}+ results · {} ms · increase max to see more",
                self.hits.len(),
                self.last_ms
            )
        } else {
            format!("{} results · {} ms", self.hits.len(), self.last_ms)
        }
    }
}

fn hit_id(index: usize) -> String {
    format!("hit-{index}")
}

fn parse_hit_id(id: &str) -> Option<usize> {
    id.strip_prefix("hit-").and_then(|rest| rest.parse().ok())
}

fn parent_folder_for_hit(hit: &Hit) -> PathBuf {
    hit.path
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| hit.path.clone())
}

fn search_folder_for_hit(hit: &Hit) -> PathBuf {
    if hit.is_dir {
        hit.path.clone()
    } else {
        parent_folder_for_hit(hit)
    }
}

fn launch_terminal_in(dir: &std::path::Path) -> Result<(), String> {
    let mut args = Vec::new();
    let program = if let Some(terminal) = std::env::var("TERMINAL")
        .ok()
        .filter(|value| !value.trim().is_empty())
    {
        let mut parts = terminal.split_whitespace();
        let Some(program) = parts.next() else {
            return Err("$TERMINAL is empty".to_owned());
        };
        args.extend(parts.map(str::to_owned));
        PathBuf::from(program)
    } else {
        const CANDIDATES: &[&str] = &[
            "xdg-terminal-exec",
            "x-terminal-emulator",
            "alacritty",
            "kitty",
            "foot",
            "wezterm",
            "konsole",
            "gnome-terminal",
            "xfce4-terminal",
            "mate-terminal",
            "tilix",
        ];
        CANDIDATES
            .iter()
            .find_map(|name| find_on_path(name))
            .ok_or_else(|| "no terminal emulator found; set $TERMINAL".to_owned())?
    };
    Command::new(&program)
        .args(args)
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("{}: {err}", program.display()))
}

fn push_suggestion(out: &mut Vec<String>, candidate: String, lower_query: &str) {
    if out.len() < 5
        && candidate.to_lowercase() != lower_query
        && !out.iter().any(|item| item == &candidate)
    {
        out.push(candidate);
    }
}

fn default_settings_path() -> Option<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("HOME")?).join(".config"),
    };
    Some(base.join("plocatething").join("settings"))
}

fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn normalize_search_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a folder path.".to_owned());
    }
    let expanded = if trimmed == "~" {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(trimmed))
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        match std::env::var_os("HOME") {
            Some(home) => PathBuf::from(home).join(rest),
            None => PathBuf::from(trimmed),
        }
    } else {
        PathBuf::from(trimmed)
    };
    if !expanded.is_absolute() {
        return Err("Use an absolute path starting with /.".to_owned());
    }
    let text = expanded.to_string_lossy();
    let normalized = if text == "/" {
        "/".to_owned()
    } else {
        text.trim_end_matches('/').to_owned()
    };
    Ok(PathBuf::from(normalized))
}

fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    s.now = now;

    if let Some(until) = s.copy_feedback_until
        && now >= until
    {
        s.copy_feedback_until = None;
        changed = true;
    }

    if s.settings_dirty {
        match s.settings_save_due {
            None => {
                s.settings_save_due = Some(now + 0.25);
                tx.wake_after(Duration::from_millis(250));
            }
            Some(due) if now >= due => {
                s.save_settings();
                s.settings_dirty = false;
                s.settings_save_due = None;
            }
            _ => {}
        }
    }

    if let Some(status) = s.status_probe.take() {
        s.db_status = Some(status);
        changed = true;
    }

    if let Some(outcome) = s.updater.take() {
        s.finish_database_update(outcome);
        tx.instant();
        changed = true;
    }

    if let Some(batch) = s.searcher.poll() {
        if batch.error.is_none() {
            s.remember_search(&batch.query);
        }
        s.error = batch.error;
        s.last_ms = batch.elapsed.as_millis();
        s.hits = batch.hits;
        s.truncated = batch.truncated;
        if let Some(selected) = s.selected_index()
            && selected >= s.hits.len()
        {
            s.table.reset_selection();
        }
        tx.instant();
        changed = true;
    }

    if s.query_too_short(&s.query.text) && !s.hits.is_empty() {
        s.hits.clear();
        s.truncated = false;
        s.table.reset_selection();
        changed = true;
    }

    changed
}

fn on_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    handle_key(s, ev, tx, false)
}

/// Shared shortcut handler for the focused search field and the window fallback.
fn probe_db_status() -> DbStatus {
    let modified = std::fs::metadata(DB_PATH)
        .and_then(|meta| meta.modified())
        .ok();
    let next_update = Command::new("systemctl")
        .args([
            "show",
            "plocate-updatedb.timer",
            "-p",
            "NextElapseUSecRealtime",
            "--value",
        ])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| {
            let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            (!text.is_empty()).then_some(text)
        });
    DbStatus {
        modified,
        next_update,
    }
}

fn format_permissions(meta: &std::fs::Metadata) -> String {
    use std::os::unix::fs::PermissionsExt;
    let mode = meta.permissions().mode();
    let mut out = String::new();
    for shift in [6, 3, 0] {
        let bits = (mode >> shift) & 0b111;
        out.push(if bits & 0b100 != 0 { 'r' } else { '-' });
        out.push(if bits & 0b010 != 0 { 'w' } else { '-' });
        out.push(if bits & 0b001 != 0 { 'x' } else { '-' });
    }
    out
}

fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let value = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} bytes")
    } else if value < MB {
        format!("{:.1} KB ({bytes} bytes)", value / KB)
    } else if value < GB {
        format!("{:.1} MB ({bytes} bytes)", value / MB)
    } else {
        format!("{:.2} GB ({bytes} bytes)", value / GB)
    }
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

fn format_system_time_utc(time: SystemTime) -> String {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn format_age(modified: SystemTime, now: SystemTime) -> String {
    let Ok(duration) = now.duration_since(modified) else {
        return "just now".to_owned();
    };
    let secs = duration.as_secs();
    if secs < 60 {
        "just now".to_owned()
    } else if secs < 3600 {
        format!(
            "{} minute{} ago",
            secs / 60,
            if secs / 60 == 1 { "" } else { "s" }
        )
    } else if secs < 86_400 {
        format!(
            "{} hour{} ago",
            secs / 3600,
            if secs / 3600 == 1 { "" } else { "s" }
        )
    } else {
        format!(
            "{} day{} ago",
            secs / 86_400,
            if secs / 86_400 == 1 { "" } else { "s" }
        )
    }
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

fn run_updatedb() -> UpdateOutcome {
    let Some(updatedb) = find_on_path("updatedb") else {
        return UpdateOutcome {
            ok: false,
            message: "updatedb was not found; install plocate.".to_owned(),
        };
    };
    let Some(pkexec) = find_on_path("pkexec") else {
        return UpdateOutcome {
            ok: false,
            message: "pkexec was not found; install polkit to update from the UI.".to_owned(),
        };
    };

    match Command::new(pkexec).arg(updatedb).output() {
        Ok(output) if output.status.success() => UpdateOutcome {
            ok: true,
            message: "Database updated.".to_owned(),
        },
        Ok(output) => {
            let code = output.status.code();
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            let message = match code {
                Some(126) => "Database update cancelled.".to_owned(),
                Some(127) => "Authentication failed or was not provided.".to_owned(),
                _ if !stderr.is_empty() => format!("updatedb failed: {stderr}"),
                Some(code) => format!("updatedb failed (exit code {code})."),
                None => "updatedb was terminated.".to_owned(),
            };
            UpdateOutcome { ok: false, message }
        }
        Err(err) => UpdateOutcome {
            ok: false,
            message: format!("Cannot run pkexec: {err}"),
        },
    }
}

fn handle_global_shortcut(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.is_command('f') {
        s.focus_search(tx);
        return true;
    }
    if ev.is_command(',') {
        s.toggle_settings(tx);
        return true;
    }
    if ev.is_command('q') {
        s.last_action = Some(Action::Quit);
        tx.close_window();
        return true;
    }
    if ev.is_command('=') || ev.is_command('+') {
        s.adjust_scale(SCALE_STEP);
        return true;
    }
    if ev.is_command('-') || ev.is_command('_') {
        s.adjust_scale(-SCALE_STEP);
        return true;
    }
    if ev.is_command('0') {
        s.reset_scale();
        return true;
    }
    false
}

/// Shared shortcut handler for the focused search field and the window fallback.
fn handle_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx, in_text_field: bool) -> bool {
    if handle_global_shortcut(s, ev, tx) {
        return true;
    }
    if in_text_field
        && ev.key == Key::Tab
        && ev.mods.is_empty()
        && let Some(suggestion) = s.suggestions().into_iter().next()
    {
        s.apply_suggestion(&suggestion);
        return true;
    }
    if ev.mods.alt && ev.key == Key::Down && !s.recent_searches.is_empty() {
        s.history_menu_open = true;
        return true;
    }
    if ev.is_command('c') {
        if ev.mods.shift || !in_text_field {
            return s.copy_selected(tx);
        }
        return false;
    }

    match ev.key {
        Key::Up => {
            if s.hits.is_empty() {
                return false;
            }
            s.move_selection(-1, tx);
            true
        }
        Key::Down => {
            if s.hits.is_empty() {
                return false;
            }
            s.move_selection(1, tx);
            true
        }
        Key::Home if !in_text_field => {
            s.select_first(tx);
            true
        }
        Key::End if !in_text_field => {
            s.select_last(tx);
            true
        }
        Key::Enter => {
            if let Some(index) = s.selected_index() {
                s.open(index, tx);
                true
            } else {
                false
            }
        }
        Key::Escape => {
            if s.menu.is_some() {
                s.menu = None;
                return true;
            }
            if s.history_menu_open {
                s.history_menu_open = false;
                return true;
            }
            if s.scope_menu_open {
                s.scope_menu_open = false;
                return true;
            }
            if s.file_menu_open {
                s.file_menu_open = false;
                return true;
            }
            if s.help_menu_open {
                s.help_menu_open = false;
                return true;
            }
            if !s.suggestions_dismissed && !s.suggestions().is_empty() {
                s.suggestions_dismissed = true;
                return true;
            }
            if !s.query.text.is_empty() {
                s.clear_query(tx);
                return true;
            }
            false
        }
        _ => false,
    }
}

fn display_name(hit: &Hit) -> String {
    hit.path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| hit.path.display().to_string())
}

fn type_badge_label(hit: &Hit) -> String {
    if hit.is_dir {
        return "DIR".to_owned();
    }

    let Some(ext) = hit.path.extension().and_then(|ext| ext.to_str()) else {
        return "FILE".to_owned();
    };
    let lower = ext.to_ascii_lowercase();
    match lower.as_str() {
        "pdf" => "PDF".to_owned(),
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "svg" => "IMG".to_owned(),
        "mp3" | "wav" | "flac" | "ogg" | "m4a" => "AUD".to_owned(),
        "mp4" | "mkv" | "webm" | "avi" | "mov" => "VID".to_owned(),
        "zip" | "tar" | "gz" | "xz" | "bz2" | "zst" | "7z" | "rar" => "ARC".to_owned(),
        _ => {
            let mut chars = lower.chars();
            let prefix = chars.by_ref().take(3).collect::<String>();
            if chars.next().is_some() {
                format!(".{prefix}…")
            } else {
                format!(".{prefix}")
            }
        }
    }
}

/// A friendly file type, or the extension when it is not one we recognise.
fn type_label(hit: &Hit) -> String {
    if hit.is_dir {
        return "folder".to_owned();
    }
    let Some(ext) = hit.path.extension().and_then(|ext| ext.to_str()) else {
        return "file".to_owned();
    };
    let lower = ext.to_ascii_lowercase();
    let known = match lower.as_str() {
        "rs" => "Rust",
        "toml" => "TOML",
        "json" => "JSON",
        "yaml" | "yml" => "YAML",
        "xml" => "XML",
        "html" | "htm" => "HTML",
        "css" => "CSS",
        "js" | "mjs" | "cjs" => "JavaScript",
        "ts" | "tsx" => "TypeScript",
        "py" => "Python",
        "rb" => "Ruby",
        "go" => "Go",
        "c" | "h" => "C",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => "C++",
        "sh" | "bash" | "zsh" => "shell",
        "md" | "markdown" => "Markdown",
        "txt" | "log" => "text",
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "svg" => "image",
        "mp3" | "wav" | "flac" | "ogg" | "m4a" => "audio",
        "mp4" | "mkv" | "webm" | "avi" | "mov" => "video",
        "zip" | "tar" | "gz" | "xz" | "bz2" | "zst" | "7z" | "rar" => "archive",
        "pdf" => "PDF",
        "deb" | "rpm" | "pkg" | "flatpak" | "AppImage" => "package",
        "desktop" => "desktop entry",
        "so" | "dll" | "dylib" | "a" | "o" | "rlib" => "binary",
        "exe" => "executable",
        _ => {
            return if lower.len() <= 8 {
                format!(".{lower}")
            } else {
                "file".to_owned()
            };
        }
    };
    known.to_owned()
}

/// The containing directory, or `/` for a top-level entry.
fn location_label(hit: &Hit) -> String {
    hit.path
        .parent()
        .map(|dir| dir.display().to_string())
        .unwrap_or_default()
}

fn badge(hit: &Hit, k: &Kit) -> El {
    let accent = k.c.text_accent;
    let (fill, border, ink) = if hit.is_dir {
        (accent.alpha(0.16), accent.alpha(0.55), accent)
    } else {
        (k.c.layer_02, k.c.border_base, k.c.text_muted)
    };
    el().size(BADGE_WIDTH, BADGE_HEIGHT)
        .radius(4.0)
        .center()
        .fill(fill)
        .border(1.0, border)
        .help(type_label(hit))
        .child(
            text(type_badge_label(hit))
                .font(TextStyle::new(10.0, 500.0))
                .color(ink),
        )
        .a11y_hidden()
}

fn search_box(s: &State, k: &Kit) -> El {
    TextInput::new(&s.query)
        .label("Search")
        .placeholder("Search files and folders…")
        .on_edit(|s: &mut State| &mut s.query)
        .on_change(|s: &mut State, _tx| s.on_query_changed())
        .on_key_preview(|s: &mut State, ev: &KeyEvent, tx: &mut Tx| handle_key(s, ev, tx, true))
        .build(k)
        .key(SEARCH_KEY)
        .on_mount(|s: &mut State, tx: &mut Tx| {
            if s.focus_search_once {
                s.focus_search_once = false;
                tx.focus(SEARCH_KEY, false);
            }
        })
}

fn menu_bar(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let file_button = Button::new("File")
        .expanded(s.file_menu_open)
        .on_press(|s: &mut State| s.file_menu_open = !s.file_menu_open)
        .build(k)
        .key("file-button");
    let file_menu = Menu::new("file-menu")
        .trigger(file_button)
        .open(s.file_menu_open)
        .on_close(|s: &mut State| s.file_menu_open = false)
        .item(
            MenuItem::new("Settings…")
                .shortcut("ctrl+,")
                .on_select(|s: &mut State| s.open_settings_from("file-button")),
        )
        .separator()
        .item(MenuItem::new("Quit").shortcut("ctrl+q").on_select_tx(
            |s: &mut State, tx: &mut Tx| {
                s.file_menu_open = false;
                s.last_action = Some(Action::Quit);
                tx.close_window();
            },
        ))
        .build(k, layer);

    let help_button = Button::new("Help")
        .expanded(s.help_menu_open)
        .on_press(|s: &mut State| s.help_menu_open = !s.help_menu_open)
        .build(k)
        .key("help-button");
    let help_menu = Menu::new("help-menu")
        .trigger(help_button)
        .open(s.help_menu_open)
        .on_close(|s: &mut State| s.help_menu_open = false)
        .item(
            MenuItem::new("Shortcuts")
                .key("help-shortcuts")
                .on_select(|s: &mut State| {
                    s.help_menu_open = false;
                    s.info_return_key = "help-button".to_owned();
                    s.info_dialog = Some(InfoDialog::Shortcuts);
                }),
        )
        .item(
            MenuItem::new("About")
                .key("help-about")
                .on_select(|s: &mut State| {
                    s.help_menu_open = false;
                    s.info_return_key = "help-button".to_owned();
                    s.info_dialog = Some(InfoDialog::About);
                }),
        )
        .build(k, layer);

    row()
        .key("menu-bar")
        .w_full()
        .gap(4.0)
        .px(12.0)
        .py(8.0)
        .fill(k.c.page)
        .child(file_menu)
        .child(help_menu)
}

fn main_panel(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let options = row()
        .w_full()
        .gap(14.0)
        .items_center()
        .flex_wrap()
        .child(
            Checkbox::new(s.opts.basename)
                .label("Filename only")
                .on_toggle(|s: &mut State| {
                    s.opts.basename = !s.opts.basename;
                    s.mark_settings_dirty();
                    s.resubmit();
                })
                .build(k)
                .key("filename-only")
                .help("Match the filename only, rather than the full path"),
        )
        .child(
            Checkbox::new(s.opts.ignore_case)
                .label("Ignore case")
                .on_toggle(|s: &mut State| {
                    s.opts.ignore_case = !s.opts.ignore_case;
                    s.mark_settings_dirty();
                    s.resubmit();
                })
                .build(k)
                .key("ignore-case")
                .help("Treat uppercase and lowercase letters as equivalent"),
        )
        .child(el().w(1.0).h(14.0).fill(k.c.border_base).a11y_hidden())
        .child(type_filter_checkbox(
            "Documents",
            TYPE_DOCUMENTS,
            "type-documents",
            s.opts.types,
            k,
        ))
        .child(type_filter_checkbox(
            "Images",
            TYPE_IMAGES,
            "type-images",
            s.opts.types,
            k,
        ))
        .child(type_filter_checkbox(
            "Audio",
            TYPE_AUDIO,
            "type-audio",
            s.opts.types,
            k,
        ))
        .child(type_filter_checkbox(
            "Video",
            TYPE_VIDEO,
            "type-video",
            s.opts.types,
            k,
        ))
        .child(type_filter_checkbox(
            "Archives",
            TYPE_ARCHIVES,
            "type-archives",
            s.opts.types,
            k,
        ))
        .child(type_filter_checkbox(
            "Code",
            TYPE_CODE,
            "type-code",
            s.opts.types,
            k,
        ))
        .child(type_filter_checkbox(
            "Folders",
            TYPE_DIRECTORIES,
            "type-folders",
            s.opts.types,
            k,
        ));

    let mut status_row = row().w_full().gap(8.0).items_center();
    if let Some(error) = &s.error {
        status_row = status_row.child(
            text(format!("⚠ {error}"))
                .font(k.ty.text_small)
                .color(k.c.danger.fg)
                .shrink()
                .wrap(),
        );
    } else {
        status_row = status_row.child(
            text(s.status_text())
                .font(k.ty.text_small)
                .color(k.c.text_muted)
                .shrink()
                .wrap(),
        );
    }
    status_row = status_row
        .child(el().w(1.0).h(12.0).fill(k.c.border_base).a11y_hidden())
        .child(
            text("↑ ↓ Select · Enter Open · Ctrl+C Copy · Ctrl+Shift+C Copy path · Esc Clear")
                .font(k.ty.text_small)
                .color(k.c.text_muted)
                .shrink()
                .wrap(),
        );

    let recent_button = Button::new("Recent")
        .variant(ButtonVariant::Ghost)
        .disabled(s.recent_searches.is_empty())
        .expanded(s.history_menu_open && !s.recent_searches.is_empty())
        .on_press(|s: &mut State| s.history_menu_open = !s.history_menu_open)
        .build(k)
        .key("recent-button")
        .help("Recent searches (Alt+↓)");
    let mut recent_menu = Menu::new("recent-menu")
        .trigger(recent_button)
        .open(s.history_menu_open && !s.recent_searches.is_empty())
        .on_close(|s: &mut State| s.history_menu_open = false);
    for entry in &s.recent_searches {
        let query = entry.clone();
        recent_menu = recent_menu.item(MenuItem::new(query.clone()).wrap(true).on_select_tx(
            move |s: &mut State, tx: &mut Tx| {
                s.history_menu_open = false;
                s.query.replace_text(query.clone());
                let end = s.query.text.len();
                s.query.set_selection(end, end);
                s.on_query_changed();
                tx.focus(SEARCH_KEY, false);
            },
        ));
    }
    if !s.recent_searches.is_empty() {
        recent_menu = recent_menu
            .separator()
            .item(MenuItem::new("Clear history").on_select(|s: &mut State| {
                s.recent_searches.clear();
                s.history_menu_open = false;
                s.mark_settings_dirty();
            }));
    }
    let recent_control = recent_menu.build(k, layer);

    let scope_button = Button::new(format!("Scope: {}", s.scope_label()))
        .variant(ButtonVariant::Ghost)
        .expanded(s.scope_menu_open)
        .on_press(|s: &mut State| s.scope_menu_open = !s.scope_menu_open)
        .build(k)
        .key("scope-button")
        .help("Switch saved search scopes");
    let mut scope_menu = Menu::new("scope-menu")
        .trigger(scope_button)
        .open(s.scope_menu_open)
        .on_close(|s: &mut State| s.scope_menu_open = false);
    if let Some(folder) = &s.folder_scope {
        let label = format!("Stop folder-only search: {}", folder.display());
        scope_menu = scope_menu
            .item(
                MenuItem::new(label)
                    .wrap(true)
                    .on_select(|s: &mut State| s.clear_folder_scope()),
            )
            .separator();
    }
    scope_menu = scope_menu.item(
        MenuItem::new("All folders")
            .disabled(s.opts.backend == Backend::Fd)
            .checked(s.folder_scope.is_none() && s.active_paths().is_empty())
            .on_select(|s: &mut State| s.apply_scope_all()),
    );
    for (index, scope) in s.scopes.iter().enumerate() {
        let name = scope.name.clone();
        let count = scope.paths.len();
        let selected = s.folder_scope.is_none() && s.active_scope.as_deref() == Some(name.as_str());
        let label = format!(
            "{name} ({count} folder{})",
            if count == 1 { "" } else { "s" }
        );
        scope_menu = scope_menu.item(
            MenuItem::new(label)
                .wrap(true)
                .checked(selected)
                .on_select(move |s: &mut State| s.apply_scope(index)),
        );
    }
    scope_menu = scope_menu
        .separator()
        .item(MenuItem::new("Manage scopes…").on_select(|s: &mut State| {
            s.scope_menu_open = false;
            s.open_settings_section_from(SettingsSection::SearchPaths, "scope-button");
        }));
    let scope_control = scope_menu.build(k, layer);

    let mut search_row = row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(search_box(s, k).grow(1.0).shrink().min_w(0.0))
        .child(recent_control)
        .child(scope_control);
    if !s.query.text.is_empty() {
        search_row = search_row.child(
            Button::new("Clear")
                .on_press(|s: &mut State, tx: &mut Tx| s.clear_query(tx))
                .build(k)
                .key("clear")
                .help("Clear search"),
        );
    }

    suggestions_overlay(s, k, layer);

    let body_area = if s.hits.is_empty() {
        empty_state(s, k)
    } else {
        results(s, k, layer)
    };

    col()
        .key("main-panel")
        .w_full()
        .min_h(0.0)
        .padding(12.0)
        .gap(7.0)
        .radius(k.radius.md)
        .fill(if k.dark { k.c.layer_01 } else { Color::WHITE })
        .border(1.0, k.c.border_muted)
        .child(search_row)
        .child(options)
        .child(status_row)
        .child(body_area)
}

fn suggestions_overlay(s: &State, k: &Kit, layer: &mut Vec<El>) {
    let suggestions = s.suggestions();
    if suggestions.is_empty() {
        return;
    }
    let width = rune::memo::layout_with(SEARCH_KEY, |rect| rect[2])
        .filter(|width| width.is_finite() && *width > 120.0)
        .unwrap_or(320.0);
    let mut list = col()
        .key("suggestions-list")
        .role("listbox")
        .label("Search suggestions")
        .w(width)
        .padding(4.0)
        .gap(2.0)
        .hit()
        .preserve_focus_on_press(true);
    for (index, suggestion) in suggestions.into_iter().enumerate() {
        let value = suggestion.clone();
        let mut item = row()
            .w_full()
            .h(30.0)
            .px(8.0)
            .gap(8.0)
            .items_center()
            .radius(k.radius.sm)
            .hover_fill(k.c.hover)
            .press_fill(k.c.layer_02)
            .cursor(Cursor::Pointer)
            .preserve_focus_on_press(true)
            .key(format!("suggestion-{index}"))
            .role("option")
            .label(suggestion.clone())
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.apply_suggestion(&value);
                tx.focus(SEARCH_KEY, false);
            })
            .child(
                text(suggestion)
                    .font(k.ty.ui)
                    .color(k.c.text_base)
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .truncate(),
            );
        if index == 0 {
            item = item.child(
                el().px(5.0)
                    .h(18.0)
                    .center()
                    .radius(4.0)
                    .fill(k.c.layer_02)
                    .border(1.0, k.c.border_muted)
                    .child(text("Tab").font(k.ty.text_small).color(k.c.text_muted))
                    .a11y_hidden(),
            );
        }
        list = list.child(item);
    }
    let surface = popover::raised(k, list, k.radius.md);
    layer.push(popover::anchored(
        k,
        surface,
        SEARCH_KEY,
        Placement::BottomStart,
        4.0,
    ));
}

fn setting_column(label: &str, control: El, k: &Kit) -> El {
    col()
        .gap(4.0)
        .items_start()
        .child(text(label).font(k.ty.text_small).color(k.c.text_muted))
        .child(control)
}

fn type_filter_checkbox(
    label: &'static str,
    bit: u8,
    key: &'static str,
    active_mask: u8,
    k: &Kit,
) -> El {
    Checkbox::new(active_mask & bit != 0)
        .label(label)
        .on_toggle(move |s: &mut State| {
            s.opts.types ^= bit;
            s.mark_settings_dirty();
            s.resubmit();
        })
        .build(k)
        .key(key)
}

fn settings_nav_item(
    label: &'static str,
    key: &'static str,
    section: SettingsSection,
    active: bool,
    k: &Kit,
) -> El {
    row()
        .key(key)
        .role("tab")
        .label(label)
        .a11y_selected(active)
        .focusable(true)
        .focus_selected(active)
        .w_full()
        .h(30.0)
        .px(10.0)
        .center_y()
        .radius(k.radius.sm)
        .fill(if active {
            k.c.layer_02
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(k.c.hover)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State| s.settings_section = section)
        .child(text(label).font(k.ty.ui_medium).color(if active {
            k.c.text_base
        } else {
            k.c.text_muted
        }))
}

fn settings_dialog(s: &State, k: &Kit, width: f32, layer: &mut Vec<El>) {
    if !s.settings_open {
        return;
    }
    let percent = (s.ui_scale * 100.0).round() as i32;
    let reset_scale = Button::new("Reset")
        .variant(ButtonVariant::Ghost)
        .disabled((s.ui_scale - 1.0).abs() < 0.001)
        .on_press(|s: &mut State| s.reset_scale())
        .build(k)
        .key("scale-reset")
        .help("Reset interface scale to 100%");

    let slider = Slider::new("ui-scale", s.ui_scale)
        .label("Interface scale")
        .hide_label()
        .range(MIN_SCALE..=MAX_SCALE)
        .step(SCALE_STEP)
        .fill()
        .value_text(format!("{percent}%"))
        .on_change(|s: &mut State, value, _done| s.set_scale(value))
        .build(k)
        .key("ui-scale")
        .autofocus();

    let scale_label = row()
        .w_full()
        .items_center()
        .justify_between()
        .child(
            text("Interface scale")
                .font(k.ty.text_small)
                .color(k.c.text_muted),
        )
        .child(
            row()
                .gap(8.0)
                .items_center()
                .child(
                    text(format!("{percent}%"))
                        .key("ui-scale-value")
                        .font(k.ty.ui_medium)
                        .color(k.c.text_base),
                )
                .child(reset_scale),
        );

    let appearance = col()
        .w_full()
        .gap(10.0)
        .child(setting_column(
            "Theme",
            SegmentedControl::new(&["System", "Dark", "Light"], Some(s.theme.index()))
                .key("theme-selector")
                .segment_key(0, "theme-system")
                .segment_key(1, "theme-dark")
                .segment_key(2, "theme-light")
                .label("Theme")
                .on_pick(|s: &mut State, index, tx: &mut Tx| s.set_theme(index, tx))
                .build(k),
            k,
        ))
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(scale_label)
                .child(slider)
                .child(
                    text("Scales the whole interface. Ctrl+− / Ctrl+= adjust it, Ctrl+0 resets.")
                        .font(k.ty.text_small)
                        .color(k.c.text_muted)
                        .wrap(),
                ),
        );

    let mut backend_block = col()
        .w_full()
        .gap(4.0)
        .child(setting_column(
            "Search backend",
            SegmentedControl::new(&["Plocate", "fd"], Some(s.opts.backend.index()))
                .key("backend-selector")
                .segment_key(0, "backend-plocate")
                .segment_key(1, "backend-fd")
                .label("Search backend")
                .on_pick(|s: &mut State, index, _tx: &mut Tx| {
                    s.set_backend(Backend::from_index(index));
                })
                .build(k),
            k,
        ))
        .child(
            text("Plocate searches the system index. fd searches enabled search paths live and respects fd defaults.")
                .font(k.ty.text_small)
                .color(k.c.text_muted)
                .wrap(),
        );
    if s.opts.backend == Backend::Fd && s.active_paths().is_empty() {
        backend_block = backend_block.child(
            text("fd requires at least one enabled search path in Search paths.")
                .font(k.ty.text_small)
                .color(k.c.danger.fg)
                .wrap()
                .key("fd-search-path-warning"),
        );
    }

    let search_settings = col()
        .w_full()
        .gap(12.0)
        .child(backend_block)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(
                    text("Search after")
                        .font(k.ty.text_small)
                        .color(k.c.text_muted),
                )
                .child(
                    NumberField::new(&s.min_chars_field)
                        .label("Minimum search characters")
                        .range(MIN_QUERY_CHARS as f64..=MAX_QUERY_CHARS as f64)
                        .integer()
                        .step(1.0)
                        .allow_empty(false)
                        .stepper(true)
                        .width(Some(104.0))
                        .on_edit(|s: &mut State| &mut s.min_chars_field)
                        .on_change(|s: &mut State, value| {
                            if let Some(value) = value {
                                s.set_min_query_chars(value as usize);
                            }
                        })
                        .build(k)
                        .key("min-query-chars"),
                )
                .child(
                    text("characters before searching.")
                        .font(k.ty.text_small)
                        .color(k.c.text_muted)
                        .shrink()
                        .wrap(),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(
                    text("Max results")
                        .font(k.ty.text_small)
                        .color(k.c.text_muted),
                )
                .child(
                    NumberField::new(&s.limit_field)
                        .label("Max results")
                        .range(MIN_LIMIT as f64..=MAX_LIMIT as f64)
                        .integer()
                        .step(100.0)
                        .page_step(1000.0)
                        .allow_empty(false)
                        .stepper(true)
                        .width(Some(104.0))
                        .on_edit(|s: &mut State| &mut s.limit_field)
                        .on_change(|s: &mut State, value| {
                            if let Some(value) = value {
                                s.set_limit(value as usize);
                            }
                        })
                        .build(k)
                        .key("max-results"),
                )
                .child(
                    text("Files returned per search.")
                        .font(k.ty.text_small)
                        .color(k.c.text_muted)
                        .shrink()
                        .wrap(),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    Checkbox::new(s.show_suggestions)
                        .label("Show search suggestions")
                        .on_toggle(|s: &mut State| {
                            s.show_suggestions = !s.show_suggestions;
                            s.mark_settings_dirty();
                        })
                        .build(k)
                        .key("show-suggestions"),
                )
                .child(
                    text("Suggests recent searches and matching folders in a list under the search bar. Tab accepts the first suggestion.")
                        .font(k.ty.text_small)
                        .color(k.c.text_muted)
                        .wrap(),
                ),
        );

    let path_input = TextInput::new(&s.path_input)
        .label("Add a search path")
        .placeholder("Add a folder, e.g. /home/you/projects")
        .on_edit(|s: &mut State| &mut s.path_input)
        .on_submit(|s: &mut State, _tx: &mut Tx| s.add_search_path())
        .build(k)
        .key("search-path-input")
        .grow(1.0)
        .shrink()
        .min_w(0.0);
    let add_path = Button::new("Add")
        .variant(ButtonVariant::Outline)
        .on_press(|s: &mut State| s.add_search_path())
        .build(k)
        .key("search-path-add");

    let mut search_paths = col()
        .w_full()
        .gap(8.0)
        .child(
            text("Limit results to these folders. Disable a folder to exclude it; with none enabled, plocate searches everywhere.")
                .font(k.ty.text_small)
                .color(k.c.text_muted)
                .shrink()
                .wrap(),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(path_input)
                .child(add_path),
        );
    if let Some(error) = &s.path_error {
        search_paths = search_paths.child(
            text(error.clone())
                .font(k.ty.text_small)
                .color(k.c.danger.fg)
                .shrink()
                .wrap(),
        );
    }
    if s.search_paths.is_empty() {
        search_paths = search_paths.child(
            text("No folders added — searching everywhere.")
                .font(k.ty.text_small)
                .color(k.c.text_muted)
                .shrink()
                .wrap(),
        );
    } else {
        let mut list = col().w_full().gap(4.0);
        for (index, entry) in s.search_paths.iter().enumerate() {
            let label = entry.path.display().to_string();
            let checkbox = Checkbox::new(entry.enabled)
                .label(label)
                .wrap_anywhere()
                .on_toggle(move |s: &mut State| s.toggle_search_path(index))
                .build(k)
                .key(format!("search-path-{index}"));
            let remove = Button::new("Remove")
                .variant(ButtonVariant::Ghost)
                .on_press(move |s: &mut State| s.remove_search_path(index))
                .build(k)
                .key(format!("search-path-remove-{index}"));
            list = list.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .items_center()
                    .justify_between()
                    .child(checkbox.shrink().min_w(0.0))
                    .child(remove),
            );
        }
        search_paths = search_paths.child(list);
    }

    let scope_input = TextInput::new(&s.scope_input)
        .label("Scope name")
        .placeholder("Name, e.g. Projects")
        .on_edit(|s: &mut State| &mut s.scope_input)
        .on_submit(|s: &mut State, _tx: &mut Tx| s.save_scope())
        .build(k)
        .key("scope-input")
        .grow(1.0)
        .shrink()
        .min_w(0.0);
    let save_scope = Button::new("Save current")
        .variant(ButtonVariant::Outline)
        .on_press(|s: &mut State| s.save_scope())
        .build(k)
        .key("scope-save");
    let mut scopes_ui = col()
        .w_full()
        .gap(6.0)
        .child(
            text("Saved scopes")
                .font(k.ty.text_small)
                .color(k.c.text_muted),
        )
        .child(
            text("Save the enabled search paths as a named scope.")
                .font(k.ty.text_small)
                .color(k.c.text_muted)
                .shrink()
                .wrap(),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(scope_input)
                .child(save_scope),
        );
    if let Some(error) = &s.scope_error {
        scopes_ui = scopes_ui.child(
            text(error.clone())
                .font(k.ty.text_small)
                .color(k.c.danger.fg)
                .shrink()
                .wrap(),
        );
    }
    if s.scopes.is_empty() {
        scopes_ui = scopes_ui.child(
            text("No saved scopes yet.")
                .font(k.ty.text_small)
                .color(k.c.text_muted),
        );
    } else {
        let mut list = col().w_full().gap(4.0);
        for (index, scope) in s.scopes.iter().enumerate() {
            let active = s.active_scope.as_deref() == Some(scope.name.as_str());
            let count = scope.paths.len();
            let info = col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text(scope.name.clone())
                        .font(k.ty.ui_medium)
                        .color(k.c.text_base)
                        .truncate(),
                )
                .child(
                    text(format!(
                        "{count} folder{}",
                        if count == 1 { "" } else { "s" }
                    ))
                    .font(k.ty.text_small)
                    .color(k.c.text_muted),
                );
            let controls = row()
                .gap(4.0)
                .items_center()
                .child(
                    Button::new(if active { "Active" } else { "Use" })
                        .variant(ButtonVariant::Ghost)
                        .disabled(active)
                        .on_press(move |s: &mut State| s.apply_scope(index))
                        .build(k)
                        .key(format!("scope-use-{index}")),
                )
                .child(
                    Button::new("Remove")
                        .variant(ButtonVariant::Ghost)
                        .on_press(move |s: &mut State| s.remove_scope(index))
                        .build(k)
                        .key(format!("scope-remove-{index}")),
                );
            list = list.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .items_center()
                    .child(info)
                    .child(controls),
            );
        }
        scopes_ui = scopes_ui.child(list);
    }
    search_paths = search_paths.child(scopes_ui);

    let update_button = Button::new(if s.updating {
        "Updating database…"
    } else {
        "Update database"
    })
    .variant(ButtonVariant::Outline)
    .disabled(s.updating)
    .on_press(|s: &mut State| s.start_database_update())
    .build(k)
    .key("update-database");
    let update_text = if s.updating {
        "Updating the plocate index; you may be asked for your password.".to_owned()
    } else if let Some(error) = &s.update_error {
        error.clone()
    } else if let Some(message) = &s.update_message {
        message.clone()
    } else {
        "Refresh the plocate index; you will be asked for your password.".to_owned()
    };
    let update_color = if s.update_error.is_some() && !s.updating {
        k.c.danger.fg
    } else {
        k.c.text_muted
    };
    search_paths = search_paths.child(
        col()
            .w_full()
            .gap(6.0)
            .items_start()
            .child(update_button)
            .child(
                text(update_text)
                    .font(k.ty.text_small)
                    .color(update_color)
                    .shrink()
                    .wrap(),
            ),
    );

    let mut status_col = col().w_full().gap(2.0).child(
        text("Database status")
            .font(k.ty.text_small)
            .color(k.c.text_muted),
    );
    if let Some(status) = &s.db_status {
        let updated = match status.modified {
            Some(time) => format!(
                "Updated {} ({})",
                format_system_time_utc(time),
                format_age(time, SystemTime::now())
            ),
            None => format!("Database file not found at {DB_PATH}."),
        };
        let next = status
            .next_update
            .as_ref()
            .map(|next| format!("Next scheduled update: {next}"))
            .unwrap_or_else(|| "Next scheduled update: not scheduled".to_owned());
        status_col = status_col
            .child(
                text(updated)
                    .font(k.ty.text_small)
                    .color(k.c.text_base)
                    .shrink()
                    .wrap(),
            )
            .child(
                text(next)
                    .font(k.ty.text_small)
                    .color(k.c.text_muted)
                    .shrink()
                    .wrap(),
            );
    } else {
        status_col = status_col.child(
            text("Checking database status…")
                .font(k.ty.text_small)
                .color(k.c.text_muted),
        );
    }
    search_paths = search_paths.child(status_col);

    let visible_count = s.visible_column_count();
    let column_checkbox =
        |kind: ColumnKind, label: &'static str, checked: bool, key: &'static str, k: &Kit| {
            let locked = checked && visible_count == 1;
            Checkbox::new(checked)
                .label(label)
                .disabled(locked)
                .on_toggle(move |s: &mut State| s.toggle_column(kind))
                .build(k)
                .key(key)
                .help(if locked {
                    "At least one column must stay visible"
                } else {
                    ""
                })
        };
    let columns = col().w_full().gap(8.0).child(setting_column(
        "Visible columns",
        row()
            .w_full()
            .gap(16.0)
            .items_center()
            .child(column_checkbox(
                ColumnKind::Name,
                "Name",
                s.show_name,
                "column-name",
                k,
            ))
            .child(column_checkbox(
                ColumnKind::Type,
                "Type",
                s.show_type,
                "column-type",
                k,
            ))
            .child(column_checkbox(
                ColumnKind::Location,
                "Location",
                s.show_location,
                "column-location",
                k,
            )),
        k,
    ));

    let done = Button::new("Done")
        .variant(ButtonVariant::Submit)
        .on_press(|s: &mut State, tx: &mut Tx| s.close_settings(tx))
        .build(k)
        .key("settings-done")
        .default_button();
    let footer = row().gap(8.0).child(done);

    let pane_content = match s.settings_section {
        SettingsSection::Appearance => appearance,
        SettingsSection::Search => search_settings,
        SettingsSection::SearchPaths => search_paths,
        SettingsSection::Columns => columns,
    };

    let nav = col()
        .key("settings-sections")
        .w(124.0)
        .shrink()
        .padding(6.0)
        .gap(2.0)
        .radius(k.radius.md)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_muted)
        .child(settings_nav_item(
            "Appearance",
            "settings-section-appearance",
            SettingsSection::Appearance,
            s.settings_section == SettingsSection::Appearance,
            k,
        ))
        .child(settings_nav_item(
            "Search",
            "settings-section-search",
            SettingsSection::Search,
            s.settings_section == SettingsSection::Search,
            k,
        ))
        .child(settings_nav_item(
            "Search paths",
            "settings-section-search-paths",
            SettingsSection::SearchPaths,
            s.settings_section == SettingsSection::SearchPaths,
            k,
        ))
        .child(settings_nav_item(
            "Columns",
            "settings-section-columns",
            SettingsSection::Columns,
            s.settings_section == SettingsSection::Columns,
            k,
        ));

    let pane = col()
        .key("settings-pane")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .radius(k.radius.md)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_muted)
        .clip_rounded(k.radius.md)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            col()
                .key("settings-pane-content")
                .w_full()
                .padding(12.0)
                .child(pane_content),
        );

    let body = row()
        .key("settings-body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(12.0)
        .child(nav)
        .child(pane);

    Dialog::new("settings", "Settings")
        .description("Appearance, search behavior, search paths and visible columns.")
        .width(width)
        .height(460.0)
        .body_padded(true)
        .open(s.settings_open)
        .focus_return(s.settings_return_key.clone())
        .on_close(|s: &mut State| s.settings_open = false)
        .on_key(|s: &mut State, ev: &KeyEvent, tx: &mut Tx| handle_global_shortcut(s, ev, tx))
        .footer(footer)
        .child(body)
        .build(k, layer);
}

fn property_row(label: &str, value: El, k: &Kit) -> El {
    row()
        .w_full()
        .gap(12.0)
        .items_start()
        .child(
            text(label)
                .font(k.ty.text_small)
                .color(k.c.text_muted)
                .w(96.0)
                .shrink(),
        )
        .child(value.grow(1.0).shrink().min_w(0.0))
}

fn properties_dialog(s: &State, k: &Kit, width: f32, layer: &mut Vec<El>) {
    let Some(properties) = &s.properties else {
        return;
    };
    let value = |text_value: String| {
        text(text_value)
            .font(k.ty.ui)
            .color(k.c.text_base)
            .grow(1.0)
            .shrink()
            .wrap_anywhere()
    };
    let mut content = col().w_full().gap(8.0);
    if let Some(error) = &properties.error {
        content = content.child(
            text(format!("Could not read metadata: {error}"))
                .font(k.ty.text_small)
                .color(k.c.danger.fg)
                .shrink()
                .wrap(),
        );
    }
    content = content
        .child(property_row("Name", value(properties.name.clone()), k))
        .child(property_row("Type", value(properties.kind.clone()), k));
    if let Some(size) = properties.size {
        content = content.child(property_row("Size", value(format_size(size)), k));
    }
    if let Some(modified) = properties.modified {
        content = content.child(property_row(
            "Modified",
            value(format!(
                "{} ({})",
                format_system_time_utc(modified),
                format_age(modified, SystemTime::now())
            )),
            k,
        ));
    }
    content = content.child(property_row(
        "Permissions",
        value(properties.permissions.clone()),
        k,
    ));
    content = content.child(property_row(
        "Full path",
        text(properties.path.display().to_string())
            .font(k.ty.ui)
            .color(k.c.text_base)
            .selectable(true)
            .grow(1.0)
            .shrink()
            .wrap_anywhere(),
        k,
    ));

    let done = Button::new("Done")
        .variant(ButtonVariant::Submit)
        .on_press(|s: &mut State, tx: &mut Tx| {
            s.properties = None;
            tx.focus(TABLE_KEY, false);
        })
        .build(k)
        .key("properties-done")
        .default_button()
        .autofocus();
    Dialog::new("properties", "Properties")
        .width(width)
        .fit()
        .body_padded(true)
        .open(s.properties.is_some())
        .focus_return(TABLE_KEY)
        .on_close(|s: &mut State| s.properties = None)
        .footer(row().gap(8.0).child(done))
        .child(content)
        .build(k, layer);
}

fn shortcut_row(keys: &str, description: &str, k: &Kit) -> El {
    row()
        .w_full()
        .gap(12.0)
        .items_center()
        .child(
            row().w(132.0).shrink().child(
                el().px(6.0)
                    .h(20.0)
                    .radius(4.0)
                    .center()
                    .fill(k.c.layer_02)
                    .border(1.0, k.c.border_muted)
                    .child(text(keys).font(k.ty.text_small).color(k.c.text_base)),
            ),
        )
        .child(
            text(description)
                .font(k.ty.ui)
                .color(k.c.text_base)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .wrap(),
        )
}

fn info_dialog(s: &State, k: &Kit, width: f32, layer: &mut Vec<El>) {
    let Some(kind) = s.info_dialog else {
        return;
    };
    let (title, body) = match kind {
        InfoDialog::Shortcuts => {
            let rows = [
                ("Ctrl+F", "Focus search"),
                ("Ctrl+,", "Open settings"),
                ("Ctrl+= / Ctrl+−", "Zoom in / out"),
                ("Ctrl+0", "Reset zoom"),
                ("Alt+↓", "Recent searches"),
                ("Tab", "Accept the first search suggestion"),
                ("↑ / ↓", "Move selection"),
                ("Home / End", "First / last result"),
                ("Enter", "Open selected result"),
                ("Ctrl+C", "Copy selected path"),
                ("Ctrl+Shift+C", "Copy path while typing"),
                ("Esc", "Dismiss overlays or clear search"),
                ("Ctrl+Q", "Quit"),
            ];
            let mut list = col().key("shortcuts-list").w_full().gap(5.0);
            for (keys, description) in rows {
                list = list.child(shortcut_row(keys, description, k));
            }
            ("Shortcuts", list)
        }
        InfoDialog::About => {
            let body = col()
                .key("about-content")
                .w_full()
                .gap(6.0)
                .child(
                    text("plocatething")
                        .font(TextStyle::new(22.0, 600.0))
                        .color(k.c.text_base),
                )
                .child(
                    text(format!("Version {}", env!("CARGO_PKG_VERSION")))
                        .font(k.ty.text_small)
                        .color(k.c.text_muted),
                )
                .child(
                    text("A calm file search front-end for plocate on Linux.")
                        .font(k.ty.ui)
                        .color(k.c.text_base)
                        .wrap(),
                )
                .child(
                    text(format!("Uses the system plocate index at {DB_PATH}."))
                        .font(k.ty.text_small)
                        .color(k.c.text_muted)
                        .wrap(),
                );
            ("About", body)
        }
    };
    let done = Button::new("Done")
        .variant(ButtonVariant::Submit)
        .on_press(|s: &mut State, tx: &mut Tx| {
            let return_key = s.info_return_key.clone();
            s.info_dialog = None;
            tx.focus(return_key, false);
        })
        .build(k)
        .key(match kind {
            InfoDialog::Shortcuts => "shortcuts-done",
            InfoDialog::About => "about-done",
        })
        .default_button()
        .autofocus();
    Dialog::new("info-dialog", title)
        .width(width.min(460.0))
        .fit()
        .body_padded(true)
        .open(s.info_dialog.is_some())
        .focus_return(s.info_return_key.clone())
        .on_close(|s: &mut State| s.info_dialog = None)
        .footer(row().gap(8.0).child(done))
        .child(body)
        .build(k, layer);
}

fn empty_state(s: &State, k: &Kit) -> El {
    let min_chars = s.opts.min_query_chars;
    let char_unit = if min_chars == 1 {
        "character"
    } else {
        "characters"
    };
    let title = if s.error.is_some() {
        "Search failed"
    } else if s.query.text.trim().is_empty() {
        "Find a file or folder"
    } else if s.query_too_short(&s.query.text) {
        "Keep typing"
    } else if s.searcher.is_pending() {
        "Searching…"
    } else {
        "No matches found"
    };

    let detail = if let Some(error) = &s.error {
        error.clone()
    } else if s.query.text.trim().is_empty() {
        format!("Type at least {min_chars} {char_unit} to start searching.")
    } else if s.query_too_short(&s.query.text) {
        format!("Search starts once your query has at least {min_chars} {char_unit}.")
    } else if s.searcher.is_pending() {
        format!("Looking for “{}”", s.query.text)
    } else if s.opts.basename {
        format!(
            "No files or folders match “{}”. Try another name or search full paths.",
            s.query.text
        )
    } else {
        format!(
            "No files or folders match “{}”. Try a different name.",
            s.query.text
        )
    };

    let no_matches = s.error.is_none()
        && !s.query.text.trim().is_empty()
        && !s.query_too_short(&s.query.text)
        && !s.searcher.is_pending();
    let mut actions = row().gap(8.0).items_center().flex_wrap();
    let mut has_actions = false;
    if no_matches && s.opts.types != 0 {
        actions = actions.child(
            Button::new("Clear filters")
                .variant(ButtonVariant::Outline)
                .on_press(|s: &mut State| {
                    s.opts.types = 0;
                    s.mark_settings_dirty();
                    s.resubmit();
                })
                .build(k)
                .key("empty-clear-filters"),
        );
        has_actions = true;
    }
    if no_matches && !s.active_paths().is_empty() && s.opts.backend != Backend::Fd {
        actions = actions.child(
            Button::new("Search all folders")
                .variant(ButtonVariant::Outline)
                .on_press(|s: &mut State| s.apply_scope_all())
                .build(k)
                .key("empty-search-all"),
        );
        has_actions = true;
    }
    if no_matches || s.error.is_some() {
        actions = actions.child(
            Button::new("Open settings")
                .variant(ButtonVariant::Outline)
                .on_press(|s: &mut State| s.open_settings_from(SEARCH_KEY))
                .build(k)
                .key("empty-open-settings"),
        );
        has_actions = true;
    }

    let mut content = col()
        .key("empty-state")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .center()
        .gap(8.0)
        .padding(24.0)
        .child(
            text(title)
                .font(TextStyle::new(19.0, 600.0))
                .color(k.c.text_base),
        )
        .child(
            text(detail)
                .font(k.ty.body)
                .color(k.c.text_muted)
                .wrap()
                .align(Align::Center),
        );
    if has_actions {
        content = content.child(actions);
    }
    content
}

fn results(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let mut table = Table::new(
        |s: &State| &s.table,
        |s: &mut State| &mut s.table,
        |s: &State| s.hits.len(),
        |_: &State, i| Cow::Owned(hit_id(i)),
    )
    .key(TABLE_KEY)
    .name("Results")
    .zebra(true);
    if s.show_name {
        table = table.column(
            TableColumn::new("name", "Name")
                .flex(3.0)
                .min(160.0)
                .resizable(true),
        );
    }
    if s.show_type {
        table = table.column(
            TableColumn::new("type", "Type")
                .flex(0.5)
                .min(72.0)
                .max(180.0)
                .resizable(true),
        );
    }
    if s.show_location {
        table = table.column(
            TableColumn::new("location", "Location")
                .flex(1.1)
                .min(120.0)
                .resizable(true),
        );
    }
    let table = table
        .cell({
            let k = k.clone();
            move |s: &State, i, col| match col {
                "name" => {
                    let hit = &s.hits[i];
                    let name = display_name(hit);
                    Cell::el(
                        row()
                            .w_full()
                            .min_w(0.0)
                            .gap(8.0)
                            .center_y()
                            .child(badge(hit, &k))
                            .child(
                                text(name)
                                    .font(k.ty.ui_medium)
                                    .color(k.c.text_base)
                                    .truncate()
                                    .grow(1.0),
                            )
                            .a11y_hidden(),
                    )
                    .label(format!(
                        "{} {}",
                        type_label(hit),
                        display_name(hit)
                    ))
                }
                "type" => Cell::text(type_label(&s.hits[i])).muted(),
                _ => {
                    let hit = &s.hits[i];
                    Cell::el(
                        text(location_label(hit))
                            .font(k.ty.ui)
                            .color(k.c.text_muted)
                            .truncate_middle()
                            .help(location_label(hit))
                            .a11y_hidden(),
                    )
                    .label(location_label(hit))
                }
            }
        })
        .row(move |_s: &State, i, row_el| {
            row_el.on_secondary_press(move |s: &mut State, press: PointerPress, _tx: &mut Tx| {
                let id = hit_id(i);
                if !s.table.is_selected(&id) {
                    s.table.select(id);
                }
                s.menu = Some(RowMenu {
                    index: i,
                    at: press,
                });
            })
        })
        .on_open(|s: &mut State, id: &str, tx: &mut Tx| {
            if let Some(index) = parse_hit_id(id) {
                s.open(index, tx);
            }
        })
        .build(s, k);

    let table = match &s.menu {
        Some(menu) => {
            let index = menu.index;
            context_menu("hit-menu", table, Some(menu.at))
                .item(
                    MenuItem::new("Open").on_select_tx(move |s: &mut State, tx: &mut Tx| {
                        s.menu = None;
                        s.open(index, tx);
                    }),
                )
                .item(MenuItem::new("Open parent folder").on_select_tx(
                    move |s: &mut State, tx: &mut Tx| {
                        s.menu = None;
                        s.reveal(index, tx);
                    },
                ))
                .item(
                    MenuItem::new("Open parent folder in terminal")
                        .key("hit-open-terminal")
                        .on_select(move |s: &mut State| s.open_parent_in_terminal(index)),
                )
                .separator()
                .item(
                    MenuItem::new("Search within this folder")
                        .key("hit-search-folder")
                        .on_select(move |s: &mut State| s.search_within_folder(index)),
                )
                .item(
                    MenuItem::new("Add folder to search paths")
                        .key("hit-add-search-path")
                        .on_select(move |s: &mut State| s.add_folder_to_search_paths(index)),
                )
                .separator()
                .item(
                    MenuItem::new("Copy path").on_select_tx(move |s: &mut State, tx: &mut Tx| {
                        s.menu = None;
                        s.copy_path(index, tx);
                    }),
                )
                .item(MenuItem::new("Copy parent folder path").on_select_tx(
                    move |s: &mut State, tx: &mut Tx| {
                        s.menu = None;
                        s.copy_parent_path(index, tx);
                    },
                ))
                .separator()
                .item(
                    MenuItem::new("Properties")
                        .on_select(move |s: &mut State| s.open_properties(index)),
                )
                .on_close(|s: &mut State| s.menu = None)
                .build(k, layer)
        }
        None => table,
    };

    col()
        .key("results-panel")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(table.grow(1.0).min_h(0.0))
}

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    cx.zoom(s.ui_scale);
    let dark = s.theme.is_dark(cx.system_dark());
    let k_owned = make_kit(dark);
    let k = &k_owned;
    let mut layer = Vec::new();

    let settings_width = (cx.window_width() - 48.0).clamp(340.0, 620.0);
    let menu_bar = menu_bar(s, k, &mut layer);
    let main_panel = main_panel(s, k, &mut layer);
    settings_dialog(s, k, settings_width, &mut layer);
    properties_dialog(s, k, settings_width.min(560.0), &mut layer);
    info_dialog(s, k, settings_width, &mut layer);

    let body = col()
        .key("body")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(k.c.page)
        .child(menu_bar)
        .child(
            row()
                .key("panel-wrap")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .px(8.0)
                .pb(8.0)
                .child(main_panel),
        );

    root(body, layer)
}

pub fn spec() -> AppSpec<State> {
    AppSpec {
        min_size: Some((520.0, 320.0)),
        scenes: &[
            ("empty", |_s| {}),
            ("results", |s| {
                s.query.replace_text("Cargo.toml");
                s.hits = vec![
                    Hit {
                        path: "/home/mikomi/project/Cargo.toml".into(),
                        is_dir: false,
                    },
                    Hit {
                        path: "/home/mikomi/project/src".into(),
                        is_dir: true,
                    },
                ];
                s.last_ms = 12;
                s.table.select(hit_id(0));
            }),
            ("error", |s| {
                s.query.replace_text("Cargo.toml");
                s.error = Some("cannot run plocate: No such file or directory".into());
            }),
            ("suggestions", |s| {
                s.show_suggestions = true;
                s.query.replace_text("Car");
                s.recent_searches = vec!["Cargo.toml".into(), "Cargo.lock".into()];
                s.hits = vec![
                    Hit {
                        path: "/home/mikomi/project/Cargo.toml".into(),
                        is_dir: false,
                    },
                    Hit {
                        path: "/home/mikomi/Repos/Cargo.lock".into(),
                        is_dir: false,
                    },
                ];
                s.last_ms = 12;
            }),
            ("settings", |s| {
                s.settings_open = true;
            }),
            ("settings-search", |s| {
                s.settings_open = true;
                s.settings_section = SettingsSection::Search;
            }),
            ("settings-search-paths", |s| {
                s.settings_open = true;
                s.settings_section = SettingsSection::SearchPaths;
            }),
            ("settings-columns", |s| {
                s.settings_open = true;
                s.settings_section = SettingsSection::Columns;
            }),
            ("shortcuts", |s| {
                s.info_dialog = Some(InfoDialog::Shortcuts);
            }),
            ("about", |s| {
                s.info_dialog = Some(InfoDialog::About);
            }),
            ("light", |s| {
                s.theme = ThemePref::Light;
                s.query.replace_text("Cargo.toml");
                s.hits = vec![
                    Hit {
                        path: "/home/mikomi/project/Cargo.toml".into(),
                        is_dir: false,
                    },
                    Hit {
                        path: "/home/mikomi/project/src".into(),
                        is_dir: true,
                    },
                ];
                s.last_ms = 12;
                s.table.select(hit_id(0));
            }),
            ("settings-light", |s| {
                s.theme = ThemePref::Light;
                s.settings_open = true;
            }),
            ("scaled", |s| {
                s.ui_scale = 1.5;
                s.query.replace_text("Cargo.toml");
                s.hits = vec![
                    Hit {
                        path: "/home/mikomi/project/Cargo.toml".into(),
                        is_dir: false,
                    },
                    Hit {
                        path: "/home/mikomi/project/src".into(),
                        is_dir: true,
                    },
                ];
                s.last_ms = 12;
            }),
        ],
        setup: Some(|s: &mut State, waker| {
            s.searcher.set_waker(waker.clone());
            s.status_probe.set_waker(waker.clone());
            s.updater.set_waker(waker);
        }),
        poll: Some(poll),
        on_key: Some(on_key),
        ..AppSpec::new("plocatething", (980.0, 640.0), State::load, view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{App, Env, Mods, Runtime};

    const DT: f64 = 1.0 / 60.0;

    fn app_runtime() -> Runtime<State> {
        let test_spec = AppSpec {
            init: State::default,
            ..spec()
        };
        App::new(test_spec).headless_runtime((980.0, 640.0), Env::new(true, 1.0))
    }

    fn runtime() -> Runtime<State> {
        let mut rt = app_runtime();
        rt.state.shell_actions = false;
        rt.state.query.replace_text("rsx");
        rt.state.hits = vec![
            Hit {
                path: "/home/mikomi/project/src/main.rs".into(),
                is_dir: false,
            },
            Hit {
                path: "/home/mikomi/project/src".into(),
                is_dir: true,
            },
            Hit {
                path: "/home/mikomi/project/README.md".into(),
                is_dir: false,
            },
        ];
        rt
    }

    fn press(rt: &mut Runtime<State>, ev: KeyEvent) {
        rt.key(ev);
        rt.frame(DT);
    }

    fn ctrl_key(key: Key, shift: bool) -> KeyEvent {
        KeyEvent {
            key,
            mods: Mods {
                shift,
                cmd: true,
                ..Mods::NONE
            },
        }
    }

    fn have_plocate() -> bool {
        std::process::Command::new("plocate")
            .args(["-b", "-l", "1", "--", "a"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok()
    }

    #[test]
    fn typing_runs_a_real_search() {
        if !have_plocate() {
            eprintln!("skipping: no plocate database available");
            return;
        }
        let mut rt = app_runtime();
        rt.frame(0.0);
        for ch in "plocate.db".chars() {
            rt.key(KeyEvent::from(Key::Text(ch.to_string())));
            rt.frame(DT);
        }
        let mut found = false;
        for _ in 0..400 {
            if rt
                .state
                .hits
                .iter()
                .any(|h| h.path.to_string_lossy().contains("plocate.db"))
            {
                found = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
            rt.frame(DT);
        }
        assert!(
            found,
            "expected plocate.db in hits, status: {}",
            rt.state.status_text()
        );
    }

    #[test]
    fn zoom_shortcuts_scale_and_reset() {
        let mut rt = app_runtime();
        rt.frame(0.0);
        press(&mut rt, ctrl_key(Key::Command('='), false));
        assert!(
            (rt.state.ui_scale - 1.05).abs() < 1e-4,
            "got {}",
            rt.state.ui_scale
        );
        press(&mut rt, ctrl_key(Key::Command('-'), false));
        press(&mut rt, ctrl_key(Key::Command('-'), false));
        assert!(
            (rt.state.ui_scale - 0.95).abs() < 1e-4,
            "got {}",
            rt.state.ui_scale
        );
        press(&mut rt, ctrl_key(Key::Command('0'), false));
        assert!(
            (rt.state.ui_scale - 1.0).abs() < 1e-4,
            "got {}",
            rt.state.ui_scale
        );
    }

    #[test]
    fn ctrl_f_closes_settings_and_selects_search_text() {
        let mut rt = app_runtime();
        rt.frame(0.0);
        rt.update(|s, _| {
            s.query.replace_text("src/main.rs");
            s.hits = vec![Hit {
                path: "/x/src/main.rs".into(),
                is_dir: false,
            }];
        });
        rt.frame(DT);
        press(&mut rt, ctrl_key(Key::Command(','), false));
        rt.frame(DT);
        assert!(rt.state.settings_open);
        assert!(!rt.state.query.focused, "settings should take focus");
        press(&mut rt, ctrl_key(Key::Command('f'), false));
        assert!(!rt.state.settings_open);
        assert!(rt.state.query.focused);
        assert_eq!(rt.state.query.selected(), "src/main.rs");
    }

    #[test]
    fn settings_shortcut_toggles_the_dialog() {
        let mut rt = app_runtime();
        rt.frame(0.0);
        press(&mut rt, ctrl_key(Key::Command(','), false));
        assert!(rt.state.settings_open);
        rt.frame(DT);
        press(&mut rt, ctrl_key(Key::Command(','), false));
        assert!(!rt.state.settings_open);
        press(&mut rt, ctrl_key(Key::Command(','), false));
        assert!(rt.state.settings_open);
    }

    #[test]
    fn theme_setting_switches_to_light() {
        let mut rt = app_runtime();
        rt.frame(0.0);
        press(&mut rt, ctrl_key(Key::Command(','), false));
        rt.frame(DT);
        rt.click("theme-light");
        rt.frame(DT);
        assert_eq!(rt.state.theme, ThemePref::Light);
        rt.click("theme-dark");
        rt.frame(DT);
        assert_eq!(rt.state.theme, ThemePref::Dark);
        rt.click("theme-system");
        rt.frame(DT);
        assert_eq!(rt.state.theme, ThemePref::System);
    }

    #[test]
    fn search_paths_can_be_added_toggled_and_removed() {
        let mut rt = app_runtime();
        rt.update(|s, _| {
            s.path_input.replace_text("/home/");
            s.add_search_path();
            assert_eq!(s.search_paths.len(), 1);
            assert_eq!(s.search_paths[0].path, PathBuf::from("/home"));
            assert!(s.search_paths[0].enabled);
            assert_eq!(s.path_error, None);

            s.path_input.replace_text("/home");
            s.add_search_path();
            assert!(s.path_error.is_some(), "duplicate path should be rejected");
            assert_eq!(s.search_paths.len(), 1);

            s.path_error = None;
            s.path_input.replace_text("relative/path");
            s.add_search_path();
            assert!(s.path_error.is_some(), "relative path should be rejected");
            assert_eq!(s.search_paths.len(), 1);

            s.toggle_search_path(0);
            assert!(!s.search_paths[0].enabled);
            assert!(s.active_paths().is_empty());

            s.toggle_search_path(0);
            assert!(s.search_paths[0].enabled);
            assert_eq!(s.active_paths(), vec![PathBuf::from("/home")]);

            s.remove_search_path(0);
            assert!(s.search_paths.is_empty());
        });
        assert_eq!(normalize_search_path("~/projects").unwrap(), {
            let home = std::env::var_os("HOME").map(PathBuf::from).unwrap();
            home.join("projects")
        });
        assert_eq!(normalize_search_path("/").unwrap(), PathBuf::from("/"));
        assert!(normalize_search_path("   ").is_err());
    }

    #[test]
    fn columns_can_be_toggled_but_one_stays_visible() {
        let mut rt = app_runtime();
        rt.update(|s, _| {
            assert_eq!(s.visible_column_count(), 3);
            s.toggle_column(ColumnKind::Name);
            assert!(!s.show_name);
            s.toggle_column(ColumnKind::Type);
            assert!(!s.show_type);
            assert_eq!(s.visible_column_count(), 1);
            s.toggle_column(ColumnKind::Location);
            assert!(s.show_location, "the last visible column cannot be hidden");
            assert_eq!(s.visible_column_count(), 1);
        });
    }

    #[test]
    fn settings_are_saved_and_restored() {
        let dir =
            std::env::temp_dir().join(format!("plocatething-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("settings");

        let mut rt = app_runtime();
        rt.frame(0.0);
        rt.update(|s, tx| {
            s.settings_path = Some(path.clone());
            s.set_theme(ThemePref::Light.index(), tx);
            s.set_scale(1.25);
            s.opts.basename = false;
            s.opts.ignore_case = false;
            s.show_suggestions = true;
            s.set_backend(Backend::Fd);
            s.mark_settings_dirty();
            s.set_limit(2500);
            s.set_min_query_chars(4);
            s.path_input.replace_text("/home");
            s.add_search_path();
            s.path_input.replace_text("/etc");
            s.add_search_path();
            s.toggle_search_path(1);
            s.toggle_column(ColumnKind::Type);
        });
        for _ in 0..40 {
            rt.frame(DT);
        }
        assert!(
            path.exists(),
            "debounced settings save should write the file"
        );

        let loaded = State::load_from_path(path.clone());
        assert_eq!(loaded.theme, ThemePref::Light);
        assert!((loaded.ui_scale - 1.25).abs() < 1e-4);
        assert!(!loaded.opts.basename);
        assert!(!loaded.opts.ignore_case);
        assert_eq!(loaded.opts.limit, 2500);
        assert_eq!(loaded.limit_field.value(), Some(2500.0));
        assert_eq!(loaded.opts.min_query_chars, 4);
        assert_eq!(loaded.min_chars_field.value(), Some(4.0));
        assert_eq!(loaded.opts.backend, Backend::Fd);
        assert!(loaded.show_name);
        assert!(!loaded.show_type);
        assert!(loaded.show_location);
        assert!(loaded.show_suggestions);
        assert_eq!(loaded.search_paths.len(), 2);
        assert_eq!(loaded.search_paths[0].path, PathBuf::from("/home"));
        assert!(loaded.search_paths[0].enabled);
        assert_eq!(loaded.search_paths[1].path, PathBuf::from("/etc"));
        assert!(!loaded.search_paths[1].enabled);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn suggestions_are_opt_in_from_settings() {
        let mut rt = app_runtime();
        rt.frame(0.0);
        assert!(!rt.state.show_suggestions);
        rt.update(|s, tx| {
            s.remember_search("Cargo.toml");
            s.query.replace_text("Car");
            tx.focus("search", false);
        });
        rt.frame(DT);
        assert!(rt.find("suggestions-list").is_none());
        press(&mut rt, KeyEvent::from(Key::Tab));
        assert_eq!(rt.state.query.text, "Car");

        press(&mut rt, ctrl_key(Key::Command(','), false));
        rt.frame(DT);
        rt.click("settings-section-search");
        rt.frame(DT);
        assert!(rt.find("show-suggestions").is_some());
        rt.click("show-suggestions");
        rt.frame(DT);
        assert!(rt.state.show_suggestions);
        press(&mut rt, ctrl_key(Key::Command(','), false));
        rt.frame(DT);
        assert!(rt.find("suggestions-list").is_some());
        assert!(rt.find("suggestion-0").is_some());
    }

    #[test]
    fn recent_searches_produce_suggestions_and_tab_completes() {
        let mut rt = app_runtime();
        rt.frame(0.0);
        rt.update(|s, tx| {
            s.show_suggestions = true;
            s.remember_search("Cargo.toml");
            s.remember_search("README.md");
            s.remember_search("Cargo.toml");
            s.query.replace_text("Car");
            tx.focus("search", false);
        });
        rt.frame(DT);
        assert_eq!(rt.state.recent_searches, vec!["Cargo.toml", "README.md"]);
        assert!(rt.state.suggestions().contains(&"Cargo.toml".to_owned()));
        assert!(rt.find("suggestion-0").is_some());
        press(&mut rt, KeyEvent::from(Key::Tab));
        assert_eq!(rt.state.query.text, "Cargo.toml");

        rt.update(|s, _| {
            s.query.replace_text("/home/mi");
            s.hits = vec![Hit {
                path: "/home/mikomi/project/src/main.rs".into(),
                is_dir: false,
            }];
        });
        assert!(
            rt.state
                .suggestions()
                .iter()
                .any(|item| item == "/home/mikomi/")
        );

        rt.update(|s, _| {
            s.query.replace_text("Car");
            s.recent_searches = vec!["Cargo.toml".into(), "Cargo.lock".into()];
        });
        rt.frame(DT);
        assert!(rt.find("suggestions-list").is_some());
        rt.click("suggestion-1");
        rt.frame(DT);
        assert_eq!(rt.state.query.text, "Cargo.lock");
        assert!(rt.state.query.focused);
        assert!(rt.find("suggestions-list").is_none());

        rt.update(|s, _| {
            s.query.replace_text("Car");
            s.history_menu_open = true;
        });
        rt.frame(DT);
        assert!(
            rt.find("suggestions-list").is_none(),
            "suggestions stay out of the way while a menu is open"
        );
    }

    #[test]
    fn scopes_save_apply_and_clear_paths() {
        let mut rt = app_runtime();
        rt.update(|s, _| {
            s.path_input.replace_text("/home");
            s.add_search_path();
            s.path_input.replace_text("/etc");
            s.add_search_path();
            s.scope_input.replace_text("Home");
            s.save_scope();
            assert_eq!(s.scopes.len(), 1);
            assert_eq!(s.scopes[0].name, "Home");
            assert_eq!(s.scopes[0].paths.len(), 2);
            assert_eq!(s.active_scope.as_deref(), Some("Home"));
            assert_eq!(s.scope_label(), "Home");

            s.scope_input.replace_text("Home");
            s.save_scope();
            assert!(s.scope_error.is_some(), "duplicate scope name rejected");

            s.apply_scope_all();
            assert!(s.search_paths.is_empty());
            assert_eq!(s.scope_label(), "All");

            s.apply_scope(0);
            assert_eq!(s.search_paths.len(), 2);
            assert_eq!(s.scope_label(), "Home");

            s.remove_scope(0);
            assert!(s.scopes.is_empty());
            assert_eq!(s.active_scope, None);
        });
    }

    #[test]
    fn type_filter_checkboxes_update_options() {
        let mut rt = app_runtime();
        rt.frame(0.0);
        rt.click("type-code");
        rt.frame(DT);
        assert_eq!(rt.state.opts.types, TYPE_CODE);
        rt.click("type-documents");
        rt.frame(DT);
        assert_eq!(rt.state.opts.types, TYPE_CODE | TYPE_DOCUMENTS);
        rt.click("type-code");
        rt.frame(DT);
        assert_eq!(rt.state.opts.types, TYPE_DOCUMENTS);
        rt.click("type-folders");
        rt.frame(DT);
        assert_eq!(rt.state.opts.types, TYPE_DOCUMENTS | TYPE_DIRECTORIES);
        rt.click("type-folders");
        rt.frame(DT);
        assert_eq!(rt.state.opts.types, TYPE_DOCUMENTS);
    }

    #[test]
    fn properties_dialog_shows_metadata_and_closes_on_enter() {
        let cargo = std::env::current_dir().unwrap().join("Cargo.toml");
        let size = std::fs::metadata(&cargo).unwrap().len();
        let mut rt = app_runtime();
        rt.frame(0.0);
        rt.update(|s, _| {
            s.query.replace_text("Cargo.toml");
            s.hits = vec![Hit {
                path: cargo.clone(),
                is_dir: false,
            }];
            s.open_properties(0);
        });
        rt.frame(DT);
        let properties = rt.state.properties.as_ref().expect("properties open");
        assert_eq!(properties.name, "Cargo.toml");
        assert_eq!(properties.kind, "TOML");
        assert_eq!(properties.size, Some(size));
        assert_eq!(properties.permissions.len(), 9);
        assert!(rt.find("properties-done").is_some());
        press(&mut rt, KeyEvent::from(Key::Enter));
        assert!(rt.state.properties.is_none());
    }

    #[test]
    fn database_status_formats_and_lands_from_probe() {
        assert_eq!(
            format_system_time_utc(UNIX_EPOCH),
            "1970-01-01 00:00:00 UTC"
        );
        assert_eq!(format_size(1024), "1.0 KB (1024 bytes)");
        assert_eq!(
            format_age(UNIX_EPOCH, UNIX_EPOCH + Duration::from_secs(90)),
            "1 minute ago"
        );

        let mut rt = app_runtime();
        rt.frame(0.0);
        rt.update(|s, _| {
            s.status_probe.request((), |_| DbStatus {
                modified: Some(UNIX_EPOCH),
                next_update: Some("Mon 2026-12-28 00:13:37 CET".into()),
            });
        });
        for _ in 0..200 {
            rt.frame(DT);
            if rt.state.db_status.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let status = rt.state.db_status.as_ref().expect("db status landed");
        assert_eq!(status.modified, Some(UNIX_EPOCH));
        assert_eq!(
            status.next_update.as_deref(),
            Some("Mon 2026-12-28 00:13:37 CET")
        );
    }

    #[test]
    fn database_update_completion_is_shown_inline() {
        let mut rt = app_runtime();
        rt.frame(0.0);
        press(&mut rt, ctrl_key(Key::Command(','), false));
        rt.frame(DT);
        rt.click("settings-section-search-paths");
        rt.frame(DT);
        assert!(rt.find("update-database").is_some());

        rt.update(|s, _| {
            s.updating = true;
            s.updater.request((), |_| UpdateOutcome {
                ok: true,
                message: "Database updated.".into(),
            });
        });
        for _ in 0..200 {
            rt.frame(DT);
            if !rt.state.updating {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!rt.state.updating);
        assert_eq!(
            rt.state.update_message.as_deref(),
            Some("Database updated.")
        );
        assert_eq!(rt.state.update_error, None);

        rt.update(|s, _| {
            s.updating = true;
            s.updater.request((), |_| UpdateOutcome {
                ok: false,
                message: "Update cancelled.".into(),
            });
        });
        for _ in 0..200 {
            rt.frame(DT);
            if !rt.state.updating {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!rt.state.updating);
        assert_eq!(rt.state.update_error.as_deref(), Some("Update cancelled."));
        assert_eq!(rt.state.update_message, None);
    }

    #[test]
    fn backend_setting_switches_and_warns_for_fd_without_paths() {
        let mut rt = app_runtime();
        rt.frame(0.0);
        assert_eq!(rt.state.opts.backend, Backend::Plocate);
        press(&mut rt, ctrl_key(Key::Command(','), false));
        rt.frame(DT);
        rt.click("settings-section-search");
        rt.frame(DT);
        assert!(rt.find("backend-selector").is_some());
        assert!(rt.find("fd-search-path-warning").is_none());

        rt.click("backend-fd");
        rt.frame(DT);
        assert_eq!(rt.state.opts.backend, Backend::Fd);
        assert!(rt.find("fd-search-path-warning").is_some());

        rt.click("backend-plocate");
        rt.frame(DT);
        assert_eq!(rt.state.opts.backend, Backend::Plocate);
        assert!(rt.find("fd-search-path-warning").is_none());
    }

    #[test]
    fn settings_sections_switch_the_settings_pane() {
        let mut rt = app_runtime();
        rt.frame(0.0);
        press(&mut rt, ctrl_key(Key::Command(','), false));
        rt.frame(DT);
        assert!(rt.find("theme-selector").is_some());
        assert!(rt.find("max-results").is_none());
        assert!(rt.find("min-query-chars").is_none());
        assert!(rt.find("search-path-input").is_none());

        rt.click("settings-section-search");
        rt.frame(DT);
        assert!(rt.find("max-results").is_some());
        assert!(rt.find("min-query-chars").is_some());
        assert!(rt.find("show-suggestions").is_some());
        assert!(rt.find("backend-selector").is_some());
        assert!(rt.find("theme-selector").is_none());

        rt.click("settings-section-search-paths");
        rt.frame(DT);
        assert!(rt.find("search-path-input").is_some());
        assert!(rt.find("update-database").is_some());
        assert!(rt.find("theme-selector").is_none());

        rt.click("settings-section-columns");
        rt.frame(DT);
        assert!(rt.find("column-name").is_some());
        assert!(rt.find("search-path-input").is_none());

        rt.click("settings-section-appearance");
        rt.frame(DT);
        assert!(rt.find("theme-selector").is_some());
        assert!(rt.find("column-name").is_none());
        assert!(rt.find("max-results").is_none());
    }

    #[test]
    fn settings_dialog_focuses_scale_and_enter_closes() {
        let mut rt = app_runtime();
        rt.frame(0.0);
        press(&mut rt, ctrl_key(Key::Command(','), false));
        assert!(rt.state.settings_open);
        rt.frame(DT);
        let before = rt.state.ui_scale;
        press(&mut rt, KeyEvent::from(Key::Right));
        assert!(
            rt.state.ui_scale > before,
            "scale slider should take initial focus, scale is {}",
            rt.state.ui_scale
        );
        press(&mut rt, KeyEvent::from(Key::Enter));
        assert!(!rt.state.settings_open, "Enter should press Done");
    }

    #[test]
    fn draws_without_panicking_across_frames() {
        let mut rt = runtime();
        for _ in 0..3 {
            rt.frame(DT);
        }
    }

    #[test]
    fn a_search_box_is_focused_on_the_first_frame() {
        let mut rt = app_runtime();
        rt.frame(0.0);
        assert!(
            rt.state.query.focused,
            "the search box should take focus on launch"
        );
    }

    #[test]
    fn a_short_query_never_searches_and_shows_the_hint() {
        let mut rt = app_runtime();
        rt.frame(0.0);
        rt.update(|s, _| {
            s.query.replace_text("a");
            s.on_query_changed();
        });
        assert!(rt.state.hits.is_empty());
        assert!(
            !rt.state.searcher.is_pending(),
            "a one-character query must not run plocate"
        );
        assert!(
            rt.state.status_text().contains("at least 3 characters"),
            "got: {}",
            rt.state.status_text()
        );
    }

    #[test]
    fn minimum_query_length_setting_controls_search_start() {
        let mut rt = app_runtime();
        rt.frame(0.0);
        assert_eq!(rt.state.opts.min_query_chars, 3);
        rt.update(|s, _| {
            s.query.replace_text("ab");
            s.on_query_changed();
        });
        assert!(
            !rt.state.searcher.is_pending(),
            "two characters must not search at the default threshold"
        );
        assert!(rt.state.status_text().contains("at least 3 characters"));

        rt.update(|s, _| s.set_min_query_chars(2));
        assert!(
            rt.state.searcher.is_pending(),
            "lowering the threshold should resubmit the current query"
        );
        rt.update(|s, _| {
            s.searcher.cancel();
            s.query.replace_text("a");
            s.on_query_changed();
        });
        assert!(
            !rt.state.searcher.is_pending(),
            "one character is still too short at min 2"
        );
        assert!(!rt.state.searcher.is_pending());
    }

    #[test]
    fn type_labels_read_sensibly() {
        let file = |name: &str| Hit {
            path: name.into(),
            is_dir: false,
        };
        assert_eq!(type_label(&file("/x/a.rs")), "Rust");
        assert_eq!(type_label(&file("/x/a.toml")), "TOML");
        assert_eq!(type_label(&file("/x/a.png")), "image");
        assert_eq!(type_label(&file("/x/a.weirdext")), ".weirdext");
        assert_eq!(type_label(&file("/x/a")), "file");
        assert_eq!(type_label(&file("/x/Makefile")), "file");
        assert_eq!(
            type_label(&Hit {
                path: "/x/dir".into(),
                is_dir: true
            }),
            "folder"
        );
    }

    #[test]
    fn type_labels_ignore_extension_case() {
        let hit = Hit {
            path: "/x/Photo.PNG".into(),
            is_dir: false,
        };
        assert_eq!(type_label(&hit), "image");
    }

    #[test]
    fn location_and_name_split_the_path() {
        let hit = Hit {
            path: "/home/mikomi/src/main.rs".into(),
            is_dir: false,
        };
        assert_eq!(display_name(&hit), "main.rs");
        assert_eq!(location_label(&hit), "/home/mikomi/src");
        let top = Hit {
            path: "/Cargo.toml".into(),
            is_dir: false,
        };
        assert_eq!(location_label(&top), "/");
    }

    #[test]
    fn selection_clamps_at_both_ends() {
        let mut rt = runtime();
        rt.frame(DT);

        // No selection yet: any move starts at the top.
        press(&mut rt, KeyEvent::from(Key::Down));
        assert_eq!(rt.state.selected_index(), Some(0));

        press(&mut rt, KeyEvent::from(Key::Up));
        assert_eq!(
            rt.state.selected_index(),
            Some(0),
            "must not go above the first row"
        );

        press(&mut rt, KeyEvent::from(Key::Down));
        press(&mut rt, KeyEvent::from(Key::Down));
        press(&mut rt, KeyEvent::from(Key::Down));
        assert_eq!(
            rt.state.selected_index(),
            Some(2),
            "must clamp to the last row"
        );
    }

    #[test]
    fn selection_on_an_empty_table_is_none() {
        let mut rt = runtime();
        rt.update(|s, _| s.hits.clear());
        rt.frame(DT);
        press(&mut rt, KeyEvent::from(Key::Down));
        assert_eq!(rt.state.selected_index(), None);
    }

    #[test]
    fn copying_a_path_shows_confirmation() {
        let mut rt = runtime();
        rt.frame(DT);
        press(&mut rt, KeyEvent::from(Key::Down));
        press(&mut rt, KeyEvent::from(Key::Enter));
        assert_eq!(
            rt.state.last_action,
            Some(Action::Open("/home/mikomi/project/src/main.rs".into()))
        );

        rt.update(|s, tx| {
            s.copy_path(0, tx);
        });
        rt.frame(DT);
        assert_eq!(rt.state.status_text(), "Copied path");
        rt.update(|s, tx| {
            s.copy_parent_path(0, tx);
        });
        rt.frame(DT);
        assert_eq!(rt.state.status_text(), "Copied parent folder path");
        for _ in 0..130 {
            rt.frame(DT);
        }
        assert_ne!(rt.state.status_text(), "Copied parent folder path");
    }

    #[test]
    fn arrow_keys_navigate_while_typing_and_enter_opens() {
        let mut rt = app_runtime();
        rt.frame(0.0);
        rt.update(|s, _| {
            s.query.replace_text("rsx");
            s.hits = vec![
                Hit {
                    path: "/x/a.rs".into(),
                    is_dir: false,
                },
                Hit {
                    path: "/x/b.rs".into(),
                    is_dir: false,
                },
            ];
        });
        rt.frame(DT);

        press(&mut rt, KeyEvent::from(Key::Down));
        assert_eq!(rt.state.selected_index(), Some(0));
        press(&mut rt, KeyEvent::from(Key::Down));
        assert_eq!(rt.state.selected_index(), Some(1));
        press(&mut rt, KeyEvent::from(Key::Enter));
        assert_eq!(rt.state.last_action, Some(Action::Open("/x/b.rs".into())));
    }

    #[test]
    fn ctrl_shift_c_copies_path_while_typing() {
        let mut rt = app_runtime();
        rt.frame(0.0);
        rt.update(|s, _| {
            s.query.replace_text("rsx");
            s.hits = vec![Hit {
                path: "/x/a.rs".into(),
                is_dir: false,
            }];
            s.table.select(hit_id(0));
        });
        rt.frame(DT);
        press(&mut rt, ctrl_key(Key::Command('c'), true));
        assert_eq!(rt.state.last_action, Some(Action::Copy("/x/a.rs".into())));
    }

    #[test]
    fn escape_clears_the_query() {
        let mut rt = app_runtime();
        rt.frame(0.0);
        rt.update(|s, _| {
            s.query.replace_text("rsx");
            s.hits = vec![Hit {
                path: "/x/a.rs".into(),
                is_dir: false,
            }];
        });
        rt.frame(DT);
        press(&mut rt, KeyEvent::from(Key::Escape));
        assert!(rt.state.query.text.is_empty());
        assert!(rt.state.hits.is_empty());
    }

    #[test]
    fn help_menu_opens_shortcuts_and_about() {
        let mut rt = app_runtime();
        rt.frame(0.0);
        rt.click("help-button");
        rt.frame(DT);
        assert!(rt.state.help_menu_open);
        rt.click("help-shortcuts");
        rt.frame(DT);
        assert_eq!(rt.state.info_dialog, Some(InfoDialog::Shortcuts));
        assert!(!rt.state.help_menu_open);
        assert!(rt.find("shortcuts-list").is_some());
        assert!(rt.find("shortcuts-done").is_some());
        press(&mut rt, KeyEvent::from(Key::Enter));
        assert_eq!(rt.state.info_dialog, None);

        rt.click("help-button");
        rt.frame(DT);
        rt.click("help-about");
        rt.frame(DT);
        assert_eq!(rt.state.info_dialog, Some(InfoDialog::About));
        assert!(rt.find("about-content").is_some());
        assert!(rt.find("about-done").is_some());
        press(&mut rt, KeyEvent::from(Key::Enter));
        assert_eq!(rt.state.info_dialog, None);
    }

    #[test]
    fn context_menu_actions_are_reachable() {
        let mut rt = runtime();
        rt.frame(DT);
        rt.update(|s, _| {
            s.table.select(hit_id(1));
            s.menu = Some(RowMenu {
                index: 1,
                at: PointerPress { x: 100.0, y: 100.0 },
            });
        });
        rt.frame(DT);
        rt.update(|s, tx| s.reveal(1, tx));
        assert_eq!(
            rt.state.last_action,
            Some(Action::Reveal("/home/mikomi/project/src".into()))
        );
        rt.update(|s, tx| s.copy_path(1, tx));
        assert_eq!(
            rt.state.last_action,
            Some(Action::Copy("/home/mikomi/project/src".into()))
        );
        rt.update(|s, tx| s.copy_parent_path(1, tx));
        assert_eq!(
            rt.state.last_action,
            Some(Action::Copy("/home/mikomi/project".into()))
        );
        rt.update(|s, _| s.open_parent_in_terminal(1));
        assert_eq!(
            rt.state.last_action,
            Some(Action::OpenTerminal("/home/mikomi/project".into()))
        );
        rt.update(|s, _| s.search_within_folder(1));
        assert_eq!(
            rt.state.folder_scope,
            Some("/home/mikomi/project/src".into())
        );
        assert_eq!(rt.state.scope_label(), "Folder: src");
        assert_eq!(
            rt.state.active_paths(),
            vec![PathBuf::from("/home/mikomi/project/src")]
        );
        rt.update(|s, _| s.clear_folder_scope());
        assert_eq!(rt.state.folder_scope, None);
        rt.update(|s, _| s.add_folder_to_search_paths(1));
        assert!(rt.state.search_paths.iter().any(|entry| {
            entry.path.as_path() == std::path::Path::new("/home/mikomi/project/src")
                && entry.enabled
        }));
    }

    #[test]
    fn empty_state_offers_recovery_actions() {
        let mut rt = runtime();
        rt.update(|s, _| {
            s.searcher.cancel();
            s.query.replace_text("zzzz");
            s.hits.clear();
            s.error = None;
            s.opts.types = TYPE_CODE;
            s.search_paths = vec![SearchPath {
                path: "/home".into(),
                enabled: true,
            }];
        });
        rt.frame(DT);
        assert!(rt.find("empty-clear-filters").is_some());
        assert!(rt.find("empty-search-all").is_some());
        assert!(rt.find("empty-open-settings").is_some());

        rt.click("empty-clear-filters");
        assert_eq!(rt.state.opts.types, 0);

        rt.update(|s, _| {
            s.searcher.cancel();
            s.query.replace_text("zzzz");
            s.hits.clear();
            s.error = None;
            s.opts.types = TYPE_CODE;
            s.search_paths = vec![SearchPath {
                path: "/home".into(),
                enabled: true,
            }];
        });
        rt.frame(DT);
        rt.click("empty-search-all");
        assert!(rt.state.search_paths.is_empty());
        assert_eq!(rt.state.active_scope, None);

        rt.update(|s, _| {
            s.searcher.cancel();
            s.query.replace_text("zzzz");
            s.hits.clear();
            s.error = None;
            s.search_paths.clear();
            s.opts.types = 0;
        });
        rt.frame(DT);
        rt.click("empty-open-settings");
        rt.frame(DT);
        assert!(rt.state.settings_open);
    }

    #[test]
    fn escape_dismisses_overlays_before_clearing_the_query() {
        let mut rt = app_runtime();
        rt.frame(0.0);
        rt.update(|s, tx| {
            s.show_suggestions = true;
            s.remember_search("Cargo");
            s.query.replace_text("Car");
            s.history_menu_open = true;
            tx.focus("search", false);
        });
        rt.frame(DT);
        assert!(rt.find("suggestions-list").is_none());

        press(&mut rt, KeyEvent::from(Key::Escape));
        assert!(!rt.state.history_menu_open);
        assert_eq!(rt.state.query.text, "Car");
        rt.frame(DT);
        assert!(rt.find("suggestions-list").is_some());

        press(&mut rt, KeyEvent::from(Key::Escape));
        assert!(rt.state.suggestions_dismissed);
        assert_eq!(rt.state.query.text, "Car");
        assert!(rt.find("suggestions-list").is_none());

        press(&mut rt, KeyEvent::from(Key::Escape));
        assert!(rt.state.query.text.is_empty());
    }

    #[test]
    fn escape_closes_settings_and_restores_search_focus() {
        let mut rt = app_runtime();
        rt.frame(0.0);
        press(&mut rt, ctrl_key(Key::Command(','), false));
        assert!(rt.state.settings_open);
        assert!(!rt.state.query.focused);
        press(&mut rt, KeyEvent::from(Key::Escape));
        assert!(!rt.state.settings_open);
        assert!(rt.state.query.focused);
    }

    #[test]
    fn type_badges_use_compact_labels() {
        let hit = |path: &str, is_dir| Hit {
            path: path.into(),
            is_dir,
        };
        assert_eq!(type_badge_label(&hit("/x/folder", true)), "DIR");
        assert_eq!(type_badge_label(&hit("/x/main.rs", false)), ".rs");
        assert_eq!(type_badge_label(&hit("/x/report.pdf", false)), "PDF");
        assert_eq!(type_badge_label(&hit("/x/photo.png", false)), "IMG");
        assert_eq!(type_badge_label(&hit("/x/Makefile", false)), "FILE");
        assert_eq!(type_badge_label(&hit("/x/file.unknownext", false)), ".unk…");
    }
}
