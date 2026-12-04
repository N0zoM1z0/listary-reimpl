//! Minimal client for the reference engine's uniffi C ABI.
//!
//! Interface notes live in `docs/reverse-engineering/01-engine-api.md`.
//! Every method takes a *cloned* object handle (consumed by the callee) and
//! returns a future handle that is driven with `rust_future_poll_*` until
//! the continuation reports ready, then completed and freed.

use crate::codec::{Reader, Writer};
use std::ffi::c_void;
use std::sync::{Condvar, Mutex};

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RustBuffer {
    capacity: u64,
    len: u64,
    data: *mut u8,
}

#[repr(C)]
struct ForeignBytes {
    len: i32,
    data: *const u8,
}

#[repr(C)]
struct CallStatus {
    code: i8,
    error_buf: RustBuffer,
}

impl CallStatus {
    fn new() -> Self {
        CallStatus { code: 0, error_buf: RustBuffer { capacity: 0, len: 0, data: std::ptr::null_mut() } }
    }
}

type Handle = u64;
type Obj = *const c_void;
type Continuation = extern "C" fn(u64, i8);

#[allow(non_snake_case)]
unsafe extern "system" {
    fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
}
const LOAD_WITH_ALTERED_SEARCH_PATH: u32 = 0x8;

#[allow(dead_code)]
struct Fns {
    from_bytes: unsafe extern "C" fn(ForeignBytes, *mut CallStatus) -> RustBuffer,
    buf_free: unsafe extern "C" fn(RustBuffer, *mut CallStatus),
    contract: unsafe extern "C" fn() -> u32,
    version: unsafe extern "C" fn(*mut CallStatus) -> u32,
    ctor: unsafe extern "C" fn(RustBuffer, RustBuffer, *mut CallStatus) -> Obj,
    clone: unsafe extern "C" fn(Obj, *mut CallStatus) -> Obj,
    free: unsafe extern "C" fn(Obj, *mut CallStatus),
    shutdown: unsafe extern "C" fn(Obj, *mut CallStatus),
    start: unsafe extern "C" fn(Obj, RustBuffer) -> Handle,
    wait_for_indexers: unsafe extern "C" fn(Obj, RustBuffer) -> Handle,
    get_indexer_infos: unsafe extern "C" fn(Obj) -> Handle,
    open_session: unsafe extern "C" fn(Obj, RustBuffer) -> Handle,
    search: unsafe extern "C" fn(Obj, RustBuffer) -> Handle,
    get_search_results: unsafe extern "C" fn(Obj, RustBuffer) -> Handle,
    release_session: unsafe extern "C" fn(Obj, RustBuffer) -> Handle,
    poll_buf: unsafe extern "C" fn(Handle, Continuation, u64),
    complete_buf: unsafe extern "C" fn(Handle, *mut CallStatus) -> RustBuffer,
    free_buf: unsafe extern "C" fn(Handle),
    poll_i8: unsafe extern "C" fn(Handle, Continuation, u64),
    complete_i8: unsafe extern "C" fn(Handle, *mut CallStatus) -> i8,
    free_i8: unsafe extern "C" fn(Handle),
    poll_void: unsafe extern "C" fn(Handle, Continuation, u64),
    complete_void: unsafe extern "C" fn(Handle, *mut CallStatus),
    free_void: unsafe extern "C" fn(Handle),
}

pub struct Engine {
    f: Fns,
    obj: Obj,
}

#[derive(Debug, Clone)]
#[allow(dead_code)] // decoded for completeness
pub struct IndexerInfo {
    pub id: String,
    pub state: i32,
    pub is_updating: bool,
    pub error: Option<String>,
    pub last_change_time: u32,
    pub item_count: u32,
}

#[derive(Debug, Clone)]
#[allow(dead_code)] // decoded for completeness
pub struct Detail {
    pub path: String,
    pub is_folder: bool,
    pub file_name: String,
    pub last_write_time: u64,
    pub match_score: i32,
    pub combined_score: u64,
    pub priority: i32,
    pub indexer_type: i32,
}

/// Search request, field order as on the wire.
pub struct SearchRequest<'a> {
    pub session_id: &'a str,
    pub request_id: Option<&'a str>,
    pub query: &'a str,
    pub fuzzy: bool,
    pub max_results: i64,
    pub only_search_in_paths: &'a [String],
    pub search_for_folders: bool,
    pub search_for_files: bool,
    pub search_for_low_priority_files: bool,
    pub date_modified_start: u32,
    pub date_modified_end: u32,
    pub file_extensions: &'a [String],
    pub only_match_base_name: bool,
    pub combined_score: bool,
}

// ---- future continuation ---------------------------------------------------

static SIGNAL: (Mutex<Option<i8>>, Condvar) = (Mutex::new(None), Condvar::new());

extern "C" fn on_continue(_data: u64, poll_result: i8) {
    let (m, c) = &SIGNAL;
    *m.lock().unwrap() = Some(poll_result);
    c.notify_all();
}

/// Poll until the future reports ready (0); other values mean "poll again".
fn drive(poll: unsafe extern "C" fn(Handle, Continuation, u64), h: Handle) {
    let (m, c) = &SIGNAL;
    loop {
        *m.lock().unwrap() = None;
        // SAFETY: `h` is a live future handle; the callback is 'static.
        unsafe { poll(h, on_continue, 0) };
        let mut g = m.lock().unwrap();
        while g.is_none() {
            g = c.wait(g).unwrap();
        }
        if *g == Some(0) {
            return;
        }
    }
}

// ---- loading ---------------------------------------------------------------

unsafe fn sym<T: Copy>(module: *mut c_void, name: &str) -> Result<T, String> {
    let cname = format!("{name}\0");
    let p = unsafe { GetProcAddress(module, cname.as_ptr()) };
    if p.is_null() {
        return Err(format!("missing export {name}"));
    }
    debug_assert_eq!(std::mem::size_of::<T>(), std::mem::size_of::<*mut c_void>());
    // SAFETY: T is a function pointer type matching the export's ABI.
    Ok(unsafe { std::mem::transmute_copy(&p) })
}

impl Engine {
    /// Load the DLL and construct a `ListaryEngine`.
    pub fn load(dll: &str, user_id: &str, log_file: Option<&str>) -> Result<Engine, String> {
        let wide: Vec<u16> = dll.encode_utf16().chain([0]).collect();
        // SAFETY: plain Win32 call with a NUL-terminated path.
        let m = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
        if m.is_null() {
            return Err(format!("LoadLibrary failed for {dll}"));
        }
        let p = "ffi_listary_engine_";
        let u = "uniffi_listary_engine_fn_";
        // SAFETY: export names and signatures follow the uniffi 0.28 scaffolding.
        let f = unsafe {
            Fns {
                from_bytes: sym(m, &format!("{p}rustbuffer_from_bytes"))?,
                buf_free: sym(m, &format!("{p}rustbuffer_free"))?,
                contract: sym(m, &format!("{p}uniffi_contract_version"))?,
                version: sym(m, &format!("{u}func_get_version"))?,
                ctor: sym(m, &format!("{u}constructor_listaryengine_new"))?,
                clone: sym(m, &format!("{u}clone_listaryengine"))?,
                free: sym(m, &format!("{u}free_listaryengine"))?,
                shutdown: sym(m, &format!("{u}method_listaryengine_shutdown"))?,
                start: sym(m, &format!("{u}method_listaryengine_start"))?,
                wait_for_indexers: sym(m, &format!("{u}method_listaryengine_wait_for_indexers"))?,
                get_indexer_infos: sym(m, &format!("{u}method_listaryengine_get_indexer_infos"))?,
                open_session: sym(m, &format!("{u}method_listaryengine_open_session"))?,
                search: sym(m, &format!("{u}method_listaryengine_search"))?,
                get_search_results: sym(m, &format!("{u}method_listaryengine_get_search_results"))?,
                release_session: sym(m, &format!("{u}method_listaryengine_release_session"))?,
                poll_buf: sym(m, &format!("{p}rust_future_poll_rust_buffer"))?,
                complete_buf: sym(m, &format!("{p}rust_future_complete_rust_buffer"))?,
                free_buf: sym(m, &format!("{p}rust_future_free_rust_buffer"))?,
                poll_i8: sym(m, &format!("{p}rust_future_poll_i8"))?,
                complete_i8: sym(m, &format!("{p}rust_future_complete_i8"))?,
                free_i8: sym(m, &format!("{p}rust_future_free_i8"))?,
                poll_void: sym(m, &format!("{p}rust_future_poll_void"))?,
                complete_void: sym(m, &format!("{p}rust_future_complete_void"))?,
                free_void: sym(m, &format!("{p}rust_future_free_void"))?,
            }
        };
        // SAFETY: no arguments.
        let contract = unsafe { (f.contract)() };
        eprintln!("uniffi contract version {contract}");
        let mut e = Engine { f, obj: std::ptr::null() };
        let uid = e.raw_string(user_id)?;
        let mut w = Writer::default();
        w.opt_str(log_file);
        let log = e.buffer(&w.0)?;
        let mut st = CallStatus::new();
        // SAFETY: both buffers were allocated by the DLL and are consumed.
        let obj = unsafe { (e.f.ctor)(uid, log, &mut st) };
        e.check(st)?;
        e.obj = obj;
        Ok(e)
    }

    pub fn version(&self) -> Result<u32, String> {
        let mut st = CallStatus::new();
        // SAFETY: status out-param only.
        let v = unsafe { (self.f.version)(&mut st) };
        self.check(st)?;
        Ok(v)
    }

    // ---- buffers / status ----

    fn buffer(&self, bytes: &[u8]) -> Result<RustBuffer, String> {
        let mut st = CallStatus::new();
        // SAFETY: the DLL copies `bytes` into a new RustBuffer.
        let b = unsafe { (self.f.from_bytes)(ForeignBytes { len: bytes.len() as i32, data: bytes.as_ptr() }, &mut st) };
        self.check(st)?;
        Ok(b)
    }

    fn raw_string(&self, s: &str) -> Result<RustBuffer, String> {
        self.buffer(s.as_bytes())
    }

    /// Copy out and free a buffer returned by the DLL.
    fn take(&self, b: RustBuffer) -> Vec<u8> {
        let v = if b.data.is_null() || b.len == 0 {
            Vec::new()
        } else {
            // SAFETY: the DLL guarantees `len` initialised bytes at `data`.
            unsafe { std::slice::from_raw_parts(b.data, b.len as usize) }.to_vec()
        };
        let mut st = CallStatus::new();
        // SAFETY: `b` came from this DLL and is freed exactly once.
        unsafe { (self.f.buf_free)(b, &mut st) };
        v
    }

    fn check(&self, st: CallStatus) -> Result<(), String> {
        match st.code {
            0 => Ok(()),
            code => {
                let bytes = self.take(st.error_buf);
                let msg = if code == 1 {
                    // EngineError: variant index + message string.
                    let mut r = Reader::new(&bytes);
                    match (r.variant(), r.str()) {
                        (Ok(v), Ok(m)) => format!("engine error variant {v}: {m}"),
                        _ => format!("engine error ({} bytes)", bytes.len()),
                    }
                } else {
                    format!("engine panic: {}", String::from_utf8_lossy(&bytes))
                };
                Err(msg)
            }
        }
    }

    fn handle(&self) -> Result<Obj, String> {
        let mut st = CallStatus::new();
        // SAFETY: `obj` is a live engine handle; the clone is consumed by the next call.
        let h = unsafe { (self.f.clone)(self.obj, &mut st) };
        self.check(st)?;
        Ok(h)
    }

    fn await_buf(&self, h: Handle) -> Result<Vec<u8>, String> {
        drive(self.f.poll_buf, h);
        let mut st = CallStatus::new();
        // SAFETY: the future reported ready; complete then free it once.
        let b = unsafe { (self.f.complete_buf)(h, &mut st) };
        unsafe { (self.f.free_buf)(h) };
        self.check(st)?;
        Ok(self.take(b))
    }

    fn await_i8(&self, h: Handle) -> Result<i8, String> {
        drive(self.f.poll_i8, h);
        let mut st = CallStatus::new();
        // SAFETY: as above.
        let v = unsafe { (self.f.complete_i8)(h, &mut st) };
        unsafe { (self.f.free_i8)(h) };
        self.check(st)?;
        Ok(v)
    }

    fn await_void(&self, h: Handle) -> Result<(), String> {
        drive(self.f.poll_void, h);
        let mut st = CallStatus::new();
        // SAFETY: as above.
        unsafe { (self.f.complete_void)(h, &mut st) };
        unsafe { (self.f.free_void)(h) };
        self.check(st)
    }

    // ---- methods ----

    /// Start with one custom folder index per path (no NTFS volumes).
    pub fn start(&self, saved_index_path: &str, folders: &[String]) -> Result<Vec<IndexerInfo>, String> {
        let mut w = Writer::default();
        w.str(saved_index_path);
        // IndexedSearchIndexes { ntfs_volume_indexes: [], custom_folder_indexes }
        w.i32(0).i32(folders.len() as i32);
        for f in folders {
            // CustomFolderIndex { force_rebuild, path, update_type=Never,
            //   update_interval, update_time_of_day, update_day_of_week, watch }
            w.bool(true).str(f).variant(0).u32(0).u32(19 * 3600).u32(0).bool(false);
        }
        // PriorityRules: eight empty lists (search + sort rule sets).
        for _ in 0..8 {
            w.i32(0);
        }
        let arg = self.buffer(&w.0)?;
        // SAFETY: handle + owned argument buffer per the uniffi ABI.
        let h = unsafe { (self.f.start)(self.handle()?, arg) };
        parse_infos(&self.await_buf(h)?)
    }

    pub fn wait_for_indexers(&self, ids: &[String]) -> Result<Vec<IndexerInfo>, String> {
        let mut w = Writer::default();
        w.strs(ids);
        let arg = self.buffer(&w.0)?;
        // SAFETY: as above.
        let h = unsafe { (self.f.wait_for_indexers)(self.handle()?, arg) };
        parse_infos(&self.await_buf(h)?)
    }

    pub fn indexer_infos(&self) -> Result<Vec<IndexerInfo>, String> {
        // SAFETY: as above.
        let h = unsafe { (self.f.get_indexer_infos)(self.handle()?) };
        parse_infos(&self.await_buf(h)?)
    }

    pub fn open_session(&self, id: &str) -> Result<bool, String> {
        let arg = self.raw_string(id)?;
        // SAFETY: as above.
        let h = unsafe { (self.f.open_session)(self.handle()?, arg) };
        Ok(self.await_i8(h)? != 0)
    }

    pub fn release_session(&self, id: &str) -> Result<(), String> {
        let arg = self.raw_string(id)?;
        // SAFETY: as above.
        let h = unsafe { (self.f.release_session)(self.handle()?, arg) };
        self.await_void(h)
    }

    /// Returns `(session_id, total_count)`.
    pub fn search(&self, q: &SearchRequest<'_>) -> Result<(String, u64), String> {
        let mut w = Writer::default();
        w.str(q.session_id)
            .opt_str(q.request_id)
            .str(q.query)
            .variant(q.fuzzy as i32)
            .i64(q.max_results)
            .strs(q.only_search_in_paths)
            .i32(0) // folder_parts
            .bool(q.search_for_folders)
            .bool(q.search_for_files)
            .bool(q.search_for_low_priority_files)
            .u32(q.date_modified_start)
            .u32(q.date_modified_end)
            .strs(q.file_extensions)
            .bool(q.only_match_base_name)
            .variant(q.combined_score as i32);
        let arg = self.buffer(&w.0)?;
        // SAFETY: as above.
        let h = unsafe { (self.f.search)(self.handle()?, arg) };
        let out = self.await_buf(h)?;
        let mut r = Reader::new(&out);
        Ok((r.str()?, r.u64()?))
    }

    /// `sort`: 0 NoSort, 1 Score, 2 FileName, 3 LastWriteTime.
    pub fn results(&self, session: &str, sort: i32, descending: bool, offset: u64, len: u64) -> Result<Vec<Detail>, String> {
        let mut w = Writer::default();
        w.str(session).variant(sort).bool(descending).u64(offset).u64(len);
        let arg = self.buffer(&w.0)?;
        // SAFETY: as above.
        let h = unsafe { (self.f.get_search_results)(self.handle()?, arg) };
        let out = self.await_buf(h)?;
        let mut r = Reader::new(&out);
        let n = r.count()?;
        let mut v = Vec::with_capacity(n);
        for _ in 0..n {
            v.push(Detail {
                path: r.str()?,
                is_folder: r.bool()?,
                file_name: r.str()?,
                last_write_time: r.u64()?,
                match_score: r.i32()?,
                combined_score: r.u64()?,
                priority: r.variant()?,
                indexer_type: r.variant()?,
            });
        }
        Ok(v)
    }

    pub fn shutdown(&self) -> Result<(), String> {
        let mut st = CallStatus::new();
        // SAFETY: consumes a cloned handle.
        unsafe { (self.f.shutdown)(self.handle()?, &mut st) };
        self.check(st)
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if !self.obj.is_null() {
            let mut st = CallStatus::new();
            // SAFETY: releases our own reference exactly once.
            unsafe { (self.f.free)(self.obj, &mut st) };
        }
    }
}

fn parse_infos(bytes: &[u8]) -> Result<Vec<IndexerInfo>, String> {
    let mut r = Reader::new(bytes);
    let n = r.count()?;
    let mut v = Vec::with_capacity(n);
    for _ in 0..n {
        v.push(IndexerInfo {
            id: r.str()?,
            state: r.variant()?,
            is_updating: r.bool()?,
            error: r.opt_str()?,
            last_change_time: r.u32()?,
            item_count: r.u32()?,
        });
    }
    Ok(v)
}
