//! Background index service.
//!
//! Startup: load the snapshot and per-volume journal cursors, replay the
//! USN journal since the last run (or rebuild a volume whose journal was
//! reset), then keep every volume current from its journal on a dedicated
//! thread. Volumes that cannot be opened (no elevation, no broker) fall back
//! to a low-priority folder scan. Custom folders are scanned and re-scanned
//! on change notifications. The snapshot is written periodically and on exit.

use crate::util::log;
use lr_index::{FileTable, ScanOptions, scan_folder};
use lr_ntfs::volume::{ApplyStats, VolumeBuilder, VolumeIndex};
use lr_settings::{Settings, Store};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

pub struct IndexService {
    pub files: RwLock<FileTable>,
    pub apps: RwLock<FileTable>,
    status: Mutex<String>,
    /// Bumped on every change of `files` (incremental search invalidation, snapshot saves).
    pub generation: AtomicU64,
    volumes: Mutex<Vec<VolumeIndex>>,
    open_volumes: Mutex<Vec<Arc<std::fs::File>>>,
    stop: AtomicBool,
    store: Store,
}

impl IndexService {
    pub fn start(store: Store, settings: Settings) -> Arc<IndexService> {
        let svc = Arc::new(IndexService {
            files: RwLock::new(FileTable::new()),
            apps: RwLock::new(FileTable::new()),
            status: Mutex::new("starting".into()),
            generation: AtomicU64::new(0),
            volumes: Mutex::new(Vec::new()),
            open_volumes: Mutex::new(Vec::new()),
            stop: AtomicBool::new(false),
            store,
        });
        let s = svc.clone();
        std::thread::Builder::new()
            .name("indexer".into())
            .spawn(move || s.run(settings))
            .expect("spawn indexer thread");
        svc
    }

    /// A static service over a loaded table (no background threads): used by
    /// the offscreen checks.
    pub fn from_table(store: Store, table: FileTable, status: String) -> Arc<IndexService> {
        Arc::new(IndexService {
            files: RwLock::new(table),
            apps: RwLock::new(FileTable::new()),
            status: Mutex::new(status),
            generation: AtomicU64::new(1),
            volumes: Mutex::new(Vec::new()),
            open_volumes: Mutex::new(Vec::new()),
            stop: AtomicBool::new(false),
            store,
        })
    }

    pub fn status(&self) -> String {
        self.status.lock().unwrap().clone()
    }

    fn set_status(&self, s: impl Into<String>) {
        let s = s.into();
        log(&s);
        *self.status.lock().unwrap() = s;
    }

    fn bump(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    fn run(self: Arc<Self>, settings: Settings) {
        self.index_apps();
        let t0 = Instant::now();
        let loaded = self.load_snapshot();
        let volumes: Vec<lr_ntfs::win::NtfsVolume> = if settings.index.ntfs {
            lr_ntfs::win::ntfs_volumes().into_iter().filter(|v| !settings.index.disabled_volumes.iter().any(|d| d.eq_ignore_ascii_case(&v.letter))).collect()
        } else {
            Vec::new()
        };
        if !(loaded && self.resume(&volumes)) {
            self.full_build(&settings, &volumes);
        }
        self.apply_rules(&settings);
        let n = self.files.read().unwrap().len();
        self.set_status(format!("{} items indexed ({:.1} s)", crate::portable::group_digits(n), t0.elapsed().as_secs_f64()));
        self.save_snapshot();
        for f in self.open_volumes.lock().unwrap().iter().cloned().enumerate() {
            let s = self.clone();
            std::thread::Builder::new().name(format!("usn-{}", f.0)).spawn(move || s.tail_journal(f.0, f.1)).ok();
        }
        for cf in settings.index.custom_folders.iter().filter(|c| c.watch) {
            let s = self.clone();
            let path = PathBuf::from(&cf.path);
            let skip = settings.index.skip_folder_names.clone();
            std::thread::Builder::new().name("watch".into()).spawn(move || s.watch_folder(path, skip)).ok();
        }
        // Periodic snapshot.
        let mut saved = self.generation.load(Ordering::SeqCst);
        while !self.stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_secs(5));
            let g = self.generation.load(Ordering::SeqCst);
            if g != saved && saved_long_ago(&self.store.index_path()) {
                self.save_snapshot();
                saved = g;
            }
        }
    }

    fn index_apps(&self) {
        *self.apps.write().unwrap() = apps_table();
    }

    fn snapshot_volume_path(&self, letter: char) -> PathBuf {
        self.store.index_path().with_extension(format!("{letter}.lrvol"))
    }

    fn load_snapshot(&self) -> bool {
        let p = self.store.index_path();
        match FileTable::load(&p) {
            Ok(t) => {
                let n = t.len();
                *self.files.write().unwrap() = t;
                self.bump();
                self.set_status(format!("loaded {n} items"));
                true
            }
            Err(e) => {
                if p.exists() {
                    log(&format!("snapshot unusable ({e}), rebuilding"));
                }
                false
            }
        }
    }

    /// Replay each volume's journal from its saved cursor. Any volume that
    /// cannot resume forces a full rebuild (returns false).
    fn resume(&self, volumes: &[lr_ntfs::win::NtfsVolume]) -> bool {
        let mut states = Vec::new();
        let mut handles = Vec::new();
        for v in volumes {
            let Ok(mut vi) = VolumeIndex::load(&self.snapshot_volume_path(v.letter)) else { return false };
            let Ok(file) = lr_ntfs::win::open_volume(v.letter) else { return false };
            let Ok(j) = lr_ntfs::win::query_journal(&file) else { return false };
            if j.journal_id != vi.journal_id || vi.next_usn < j.first_usn {
                return false;
            }
            let mut buf = vec![0u8; 1 << 20];
            let mut stats = ApplyStats::default();
            let mut start = vi.next_usn;
            while start < j.next_usn {
                let Ok((next, recs)) = lr_ntfs::win::read_journal(&file, j.journal_id, start, false, &mut buf) else { return false };
                let mut t = self.files.write().unwrap();
                for r in &recs {
                    vi.apply(&mut t, r, &mut stats);
                }
                if next <= start || recs.is_empty() {
                    break;
                }
                start = next;
            }
            vi.next_usn = vi.next_usn.max(start);
            log(&format!("{}: resumed ({stats:?})", v.letter));
            states.push(vi);
            handles.push(Arc::new(file));
        }
        *self.volumes.lock().unwrap() = states;
        *self.open_volumes.lock().unwrap() = handles;
        self.bump();
        true
    }

    fn full_build(&self, settings: &Settings, volumes: &[lr_ntfs::win::NtfsVolume]) {
        let mut t = FileTable::new();
        let mut states = Vec::new();
        let mut handles = Vec::new();
        let skip = ScanOptions { skip_dirs: settings.index.skip_folder_names.clone() };
        for v in volumes {
            self.set_status(format!("indexing {}:", v.letter));
            match self.build_volume(&mut t, v.letter) {
                Ok((vi, file)) => {
                    states.push(vi);
                    handles.push(Arc::new(file));
                }
                Err(e) => {
                    log(&format!("{}: MFT unavailable ({e}); scanning folders", v.letter));
                    lower_priority();
                    let _ = scan_folder(&mut t, Path::new(&format!("{}:\\", v.letter)), &skip);
                }
            }
        }
        for cf in &settings.index.custom_folders {
            let _ = scan_folder(&mut t, Path::new(&cf.path), &skip);
        }
        *self.files.write().unwrap() = t;
        *self.volumes.lock().unwrap() = states;
        *self.open_volumes.lock().unwrap() = handles;
        self.bump();
    }

    fn build_volume(&self, t: &mut FileTable, letter: char) -> std::io::Result<(VolumeIndex, std::fs::File)> {
        let file = lr_ntfs::win::open_volume(letter)?;
        let j = lr_ntfs::win::query_journal(&file)?;
        let mut reader = lr_ntfs::mft::MftReader::open(&file)?;
        let mut b = VolumeBuilder::new(t, &format!("{letter}:"));
        reader.for_each(|e| b.add(e))?;
        let mut vi = b.finish();
        vi.journal_id = j.journal_id;
        vi.next_usn = j.next_usn;
        Ok((vi, file))
    }

    fn apply_rules(&self, settings: &Settings) {
        use lr_index::priority::*;
        let level = |p: lr_settings::model::PriorityLevel| match p {
            lr_settings::model::PriorityLevel::Ignored => lr_core::Priority::Ignored,
            lr_settings::model::PriorityLevel::Low => lr_core::Priority::Low,
            lr_settings::model::PriorityLevel::Normal => lr_core::Priority::Normal,
            lr_settings::model::PriorityLevel::High => lr_core::Priority::High,
        };
        let rules = PriorityRules {
            folders: settings.index.folder_priorities.iter().map(|f| FolderRule { folder: f.folder.clone(), priority: level(f.priority) }).collect(),
            name_regexes: settings
                .index
                .name_priorities
                .iter()
                .filter_map(|n| {
                    Some(NameRegexRule {
                        regex: regex::Regex::new(&n.regex).ok()?,
                        apply_to_files: n.apply_to_files,
                        apply_to_folders: n.apply_to_folders,
                        priority: level(n.priority),
                    })
                })
                .collect(),
            attributes: vec![AttributeRule { attribute: lr_core::FileAttributes::SYSTEM | lr_core::FileAttributes::HIDDEN, priority: lr_core::Priority::Low }],
            extensions: vec![ExtensionRule { extension: "tmp".into(), priority: lr_core::Priority::Low }],
        };
        rules.apply(&mut self.files.write().unwrap());
    }

    fn tail_journal(self: Arc<Self>, idx: usize, file: Arc<std::fs::File>) {
        let mut buf = vec![0u8; 256 << 10];
        loop {
            if self.stop.load(Ordering::SeqCst) {
                return;
            }
            let (journal_id, start) = {
                let v = self.volumes.lock().unwrap();
                let Some(vi) = v.get(idx) else { return };
                (vi.journal_id, vi.next_usn)
            };
            match lr_ntfs::win::read_journal(&file, journal_id, start, true, &mut buf) {
                Ok((next, recs)) => {
                    let mut stats = ApplyStats::default();
                    {
                        let mut t = self.files.write().unwrap();
                        let mut v = self.volumes.lock().unwrap();
                        let vi = &mut v[idx];
                        for r in &recs {
                            vi.apply(&mut t, r, &mut stats);
                        }
                        vi.next_usn = vi.next_usn.max(next);
                    }
                    if stats != ApplyStats::default() {
                        self.bump();
                    }
                }
                Err(e) => {
                    log(&format!("journal read failed: {e}"));
                    std::thread::sleep(Duration::from_secs(10));
                }
            }
        }
    }

    /// Re-scan a custom folder (debounced) whenever something below it changes.
    fn watch_folder(self: Arc<Self>, root: PathBuf, skip: Vec<String>) {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::{
            FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, ReadDirectoryChangesW,
        };
        const FILE_LIST_DIRECTORY: u32 = 1;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let Ok(dir) = std::fs::OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY)
            .share_mode(7)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&root)
        else {
            return;
        };
        let mut buf = vec![0u8; 64 << 10];
        while !self.stop.load(Ordering::SeqCst) {
            let mut returned = 0u32;
            // SAFETY: synchronous call on a directory handle we own.
            let ok = unsafe {
                ReadDirectoryChangesW(
                    HANDLE(dir.as_raw_handle()),
                    buf.as_mut_ptr().cast(),
                    buf.len() as u32,
                    true,
                    FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE,
                    Some(&mut returned),
                    None,
                    None,
                )
            };
            if ok.is_err() {
                return;
            }
            std::thread::sleep(Duration::from_secs(2)); // coalesce bursts
            self.rescan_folder(&root, &skip);
        }
    }

    fn rescan_folder(&self, root: &Path, skip: &[String]) {
        let mut fresh = FileTable::new();
        if scan_folder(&mut fresh, root, &ScanOptions { skip_dirs: skip.to_vec() }).is_err() {
            return;
        }
        let mut t = self.files.write().unwrap();
        let root_str = root.to_string_lossy().trim_end_matches(['\\', '/']).to_string();
        let old_root = t.roots().find(|&r| t.name(r).eq_ignore_ascii_case(&root_str));
        if let Some(old_root) = old_root {
            let doomed: Vec<_> = t.live_ids().filter(|&id| t.is_within(id, old_root)).collect();
            for id in doomed {
                t.remove(id);
            }
        }
        // Re-insert in parent-first order.
        let mut map = vec![lr_index::NO_PARENT; fresh.slots()];
        for id in fresh.live_ids() {
            let p = fresh.parent(id);
            let new = if p == lr_index::NO_PARENT {
                t.add_root(fresh.name(id), fresh.mtime(id))
            } else {
                t.push(map[p as usize], fresh.name(id), fresh.attrs(id), fresh.mtime(id))
            };
            map[id as usize] = new;
        }
        t.compact_names();
        drop(t);
        self.bump();
    }

    pub fn save_snapshot(&self) {
        let t = self.files.read().unwrap();
        if let Err(e) = t.save(&self.store.index_path()) {
            log(&format!("snapshot save failed: {e}"));
            return;
        }
        for vi in self.volumes.lock().unwrap().iter() {
            if let Some(letter) = vi.root_path.chars().next() {
                let _ = vi.save(&self.snapshot_volume_path(letter));
            }
        }
    }

    /// Rebuild from scratch (the `rebuild` command).
    pub fn rebuild(self: &Arc<Self>, settings: Settings) {
        let _ = std::fs::remove_file(self.store.index_path());
        let s = self.clone();
        std::thread::spawn(move || {
            let volumes: Vec<_> = lr_ntfs::win::ntfs_volumes();
            s.full_build(&settings, &volumes);
            s.apply_rules(&settings);
            s.save_snapshot();
            let n = s.files.read().unwrap().len();
            s.set_status(format!("{} items indexed", crate::portable::group_digits(n)));
        });
    }

    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        for f in self.open_volumes.lock().unwrap().iter() {
            lr_ntfs::win::cancel_io(f);
        }
        self.save_snapshot();
    }
}

/// Start Menu (common and per-user) and desktop shortcuts for the app launcher.
pub fn apps_table() -> FileTable {
    let mut t = FileTable::new();
    let env = |k: &str| std::env::var(k).ok();
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(p) = env("ProgramData") {
        roots.push(Path::new(&p).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Some(p) = env("APPDATA") {
        roots.push(Path::new(&p).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Some(p) = env("USERPROFILE") {
        roots.push(Path::new(&p).join("Desktop"));
    }
    if let Some(p) = env("PUBLIC") {
        roots.push(Path::new(&p).join("Desktop"));
    }
    for r in roots.iter().filter(|r| r.is_dir()) {
        let _ = scan_folder(&mut t, r, &ScanOptions::default());
    }
    // Keep launchable things only.
    let ids: Vec<_> = t.live_ids().collect();
    for id in ids {
        if t.is_root(id) || t.is_dir(id) {
            continue;
        }
        let n = t.name(id).to_ascii_lowercase();
        let keep = [".lnk", ".exe", ".url", ".appref-ms"].iter().any(|e| n.ends_with(e)) && !n.contains("uninstall");
        if !keep {
            t.remove(id);
        }
    }
    t
}

fn saved_long_ago(p: &Path) -> bool {
    std::fs::metadata(p).and_then(|m| m.modified()).map(|t| t.elapsed().map(|e| e > Duration::from_secs(600)).unwrap_or(true)).unwrap_or(true)
}

/// Background folder scans should not compete with the user.
fn lower_priority() {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
    // SAFETY: affects only the calling thread.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
}
