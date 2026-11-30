//! C ABI for IPADN+. iOS cannot spawn helpers, so the Play client is linked
//! in-process and driven through these functions.

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{json, Value};

static CANCEL: AtomicBool = AtomicBool::new(false);

pub fn cancelled() -> bool {
    CANCEL.load(Ordering::SeqCst)
}

fn set_cancel(v: bool) {
    CANCEL.store(v, Ordering::SeqCst);
}

/// One JSON line of helper output (same format as the CLI's stdout).
pub type EmitCb = Option<extern "C" fn(*const c_char, *mut c_void)>;

/// Run a macn-play command.
///
/// `argv_json` is a JSON array of strings, e.g. `["search","foo","--limit","25"]`.
/// `env_json` is a JSON object of extra environment variables (may be null or `{}`).
/// Existing process environment is restored afterwards.
///
/// Returns 0 on success, 2 if the session was rejected, 1 on any other error.
#[no_mangle]
pub extern "C" fn macn_play_run(
    argv_json: *const c_char,
    env_json: *const c_char,
    emit: EmitCb,
    ctx: *mut c_void,
) -> c_int {
    set_cancel(false);
    let argv: Vec<String> = match parse_argv(argv_json) {
        Ok(v) => v,
        Err(msg) => {
            emit_c(&emit, ctx, &json!({"event":"error","kind":"usage","message": msg}));
            return 1;
        }
    };
    let added = match apply_env(env_json) {
        Ok(v) => v,
        Err(msg) => {
            emit_c(&emit, ctx, &json!({"event":"error","kind":"usage","message": msg}));
            return 1;
        }
    };
    // ctx is used only during this call, on this thread (current-thread runtime).
    let ctx_val = ctx as usize;
    let hook = Box::new(move |v: &Value| emit_c(&emit, ctx_val as *mut c_void, v));
    let code = crate::with_emitter(hook, || crate::run_argv(argv));
    restore_env(&added);
    set_cancel(false);
    code
}

/// Cooperative cancel for a `macn_play_run` in progress on another thread.
#[no_mangle]
pub extern "C" fn macn_play_cancel() {
    set_cancel(true);
}

fn parse_argv(ptr: *const c_char) -> Result<Vec<String>, String> {
    if ptr.is_null() {
        return Err("argv is missing".into());
    }
    let raw = unsafe { CStr::from_ptr(ptr) }.to_string_lossy();
    let v: Value = serde_json::from_str(&raw).map_err(|e| format!("argv must be a JSON array: {e}"))?;
    let arr = v.as_array().ok_or_else(|| "argv must be a JSON array".to_string())?;
    Ok(arr.iter().map(|x| x.as_str().unwrap_or(&x.to_string()).to_string()).collect())
}

fn apply_env(ptr: *const c_char) -> Result<Vec<(String, Option<String>)>, String> {
    let mut added = Vec::new();
    if ptr.is_null() { return Ok(added); }
    let raw = unsafe { CStr::from_ptr(ptr) }.to_string_lossy();
    if raw.trim().is_empty() || raw.trim() == "null" { return Ok(added); }
    let v: Value = serde_json::from_str(&raw).map_err(|e| format!("env must be a JSON object: {e}"))?;
    let obj = v.as_object().ok_or_else(|| "env must be a JSON object".to_string())?;
    for (k, val) in obj {
        let prev = std::env::var(k).ok();
        added.push((k.clone(), prev));
        if val.is_null() {
            std::env::remove_var(k);
        } else {
            std::env::set_var(k, val.as_str().unwrap_or(&val.to_string()));
        }
    }
    Ok(added)
}

fn restore_env(added: &[(String, Option<String>)]) {
    for (k, prev) in added {
        match prev {
            Some(v) => std::env::set_var(k, v),
            None => std::env::remove_var(k),
        }
    }
}

fn emit_c(cb: &EmitCb, ctx: *mut c_void, v: &Value) {
    let Some(cb) = cb else { return };
    let line = v.to_string();
    if let Ok(c) = CString::new(line) {
        cb(c.as_ptr(), ctx);
    }
}
