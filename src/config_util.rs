// Copyright (c) 2026 PotR3288
// SPDX-License-Identifier: BSD-3-Clause
//! Config-file machinery shared by xtminer and edgecase.
//!
//! Semantics are frozen: they are the contract API clients see, and both
//! miners depend on that exact behaviour:
//!
//! - Mask token: GET /config replaces secrets with `"***"`; a PUT carrying
//!   `"***"` means "unchanged" and never clobbers the real value on disk.
//! - Deep merge: tables merge key-by-key; scalars replace wholesale;
//!   arrays of equal length merge element-wise (masked round-trip safety:
//!   each masked cell keeps its stored value), different-length arrays
//!   replace wholesale (send the full `[[pool]]` list on add/remove).
//! - RFC 7386 nulls: object-level `null` in a JSON body deletes the key so
//!   Config defaults re-apply; nulls inside arrays become `""` (TOML has no
//!   null). GET→PUT round-trips are idempotent.
//! - Validate before write: each miner's API handler parses the merged
//!   document into its own `Config` (deny_unknown_fields) and runs extra
//!   validation before touching disk, with an atomic temp+rename write;
//!   this module supplies the merge/convert primitives that make that safe.
//! - Atomic replace: [`atomic_replace`] is the single shared
//!   temp+rename config writer (unique per-call-site temp name, 0o600 floor
//!   on the temp before rename, pre-rename fsync, owner preservation for
//!   existing targets, dir fsync after). Every miner write site (API PUT
//!   /config, tuning sweeps, wizard first-writes) goes through it.
//! - File loading: [`load_toml_file`] is the shared startup/hot-reload
//!   file loader behind both miners' `Config::load` wrappers (the tri-state
//!   [`LoadResult`] distinguishes "absent" from "broken").

use serde::de::DeserializeOwned;
use serde_json::Value;
use std::path::Path;

/// Outcome of loading a config file from disk. Distinguishes "the file is
/// absent" (the caller decides whether that's fatal or a "run with defaults"
/// case) from "it exists but is broken" (always a hard error). Shared by
/// xtminer and edgecase; each miner aliases it for its own `Config` type.
#[derive(Debug)]
pub enum LoadResult<T> {
    /// The file was found and parsed successfully.
    Loaded(T),
    /// No config file exists at the given path.
    NotFound,
    /// The file exists but could not be read or parsed.
    Error(String),
}

/// Load a TOML config of type `T` from `path`.
///
/// Returns [`LoadResult::NotFound`] when the file is absent (the caller
/// decides whether that's fatal or a "run with defaults" case) and
/// [`LoadResult::Error`] when it exists but cannot be read or parsed.
/// `post_parse_hook` runs after a successful parse, before the value is
/// returned; per-miner fixups such as edgecase resolving its relative
/// solver path to an absolute one; xtminer passes an empty hook.
pub fn load_toml_file<T: DeserializeOwned>(
    path: &str,
    post_parse_hook: impl FnOnce(&mut T),
) -> LoadResult<T> {
    if !Path::new(path).exists() {
        return LoadResult::NotFound;
    }
    let file_content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(e) => return LoadResult::Error(format!("Failed to read config file: {e}")),
    };
    match toml::from_str(&file_content) {
        Ok(mut value) => {
            post_parse_hook(&mut value);
            LoadResult::Loaded(value)
        }
        Err(e) => LoadResult::Error(format!("Failed to parse config: {e}")),
    }
}

/// Mask every secret before it can leave the process over loopback. `paths`
/// are dot-separated section paths whose leaf value is either a table
/// (`[pool]` in edgecase) or an array of tables (`[[pool]]` in xtminer);
/// every table under the path gets `key` masked. Empty values stay empty
/// (nothing to hide), matching both miners' behavior; a
/// masked empty password round-trips back to "keep existing" anyway.
/// The API token always lives at `[api].token` in both miners.
pub fn mask_secrets(v: &mut Value, secrets: &[(&str, &str)]) {
    fn mask_in(obj: &mut Value, key: &str) {
        if let Some(pw) = obj.get(key).and_then(|p| p.as_str()) {
            if !pw.is_empty() {
                if let Some(o) = obj.as_object_mut() {
                    o.insert(key.to_string(), Value::String("***".into()));
                }
            }
        }
    }
    for (path, key) in secrets {
        // Reborrow so `v` stays usable for the [api].token pass below.
        let mut node: Option<&mut Value> = Some(&mut *v);
        for part in path.split('.') {
            node = node.and_then(|n| n.get_mut(part));
        }
        match node {
            Some(Value::Array(items)) => {
                for item in items.iter_mut() {
                    mask_in(item, key);
                }
            }
            Some(node) => mask_in(node, key),
            None => {}
        }
    }
    if let Some(obj) = v.get_mut("api").and_then(|a| a.as_object_mut()) {
        if let Some(tok) = obj.get("token").and_then(|t| t.as_str()) {
            if !tok.is_empty() {
                obj.insert("token".to_string(), Value::String("***".into()));
            }
        }
    }
}

/// Deep-merge `overlay` into `base`: tables merge key-by-key; scalars are
/// replaced wholesale; arrays of equal length merge element-wise (masked
/// round-trip safety), different-length arrays are replaced wholesale. The
/// literal string `"***"` (the GET /config mask token) never overwrites
/// a real value on disk, so a masked round-trip cannot clobber a secret.
/// Merging is therefore idempotent for a GET→PUT round trip.
pub fn deep_merge_toml(base: &mut toml::Value, overlay: &toml::Value) {
    let both_tables =
        matches!(base, toml::Value::Table(_)) && matches!(overlay, toml::Value::Table(_));
    let both_equal_arrays = matches!(base, toml::Value::Array(_))
        && matches!(overlay, toml::Value::Array(_))
        && base.as_array().map(|a| a.len()) == overlay.as_array().map(|a| a.len());
    if both_tables {
        let (b, o) = match (base, overlay) {
            (toml::Value::Table(b), toml::Value::Table(o)) => (b, o),
            _ => unreachable!(),
        };
        for (k, v) in o {
            match b.get_mut(k) {
                Some(existing) => deep_merge_toml(existing, v),
                None => {
                    b.insert(k.clone(), v.clone());
                }
            }
        }
    } else if both_equal_arrays {
        // Equal-length arrays merge ELEMENT-WISE: a masked round-trip PUT of
        // an xmrig-style `[[pool]]` chain (array of tables with `pass = "***"`
        // where secrets were masked) must not wipe the real credentials on
        // disk: with element-wise recursion each masked cell keeps its real
        // stored value, exactly like masked scalar fields. Different lengths
        // mean an actual add/remove edit and fall through to replacement.
        let (b, o) = match (base, overlay) {
            (toml::Value::Array(b), toml::Value::Array(o)) => (b, o),
            _ => unreachable!(),
        };
        for (bv, ov) in b.iter_mut().zip(o.iter()) {
            deep_merge_toml(bv, ov);
        }
    } else if matches!(overlay, toml::Value::String(s) if s == "***") {
        // Mask token: keep whatever is on disk.
    } else {
        *base = overlay.clone();
    }
}

/// Convert a JSON document into a TOML value (for PUT /config bodies sent as
/// JSON). Nulls become empty strings, since TOML has no null, and an explicit null
/// in a config edit is almost always "clear this field". Use
/// [`collect_null_deletions`] alongside this to get true deletions instead.
pub fn json_to_toml_value(v: &Value) -> toml::Value {
    match v {
        Value::Null => toml::Value::String(String::new()),
        Value::Bool(b) => toml::Value::Boolean(*b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                toml::Value::Integer(i)
            } else if let Some(f) = n.as_f64() {
                toml::Value::Float(f)
            } else {
                toml::Value::String(n.to_string())
            }
        }
        Value::String(s) => toml::Value::String(s.clone()),
        Value::Array(a) => toml::Value::Array(a.iter().map(json_to_toml_value).collect()),
        Value::Object(o) => {
            let mut t = toml::map::Map::new();
            for (k, val) in o {
                t.insert(k.clone(), json_to_toml_value(val));
            }
            toml::Value::Table(t)
        }
    }
}

/// Collect object-level `null` paths from a JSON document: the RFC 7386
/// deletions applied after the merge. Nulls inside arrays are not deletions;
/// they convert to "" like any other non-object value.
pub fn collect_null_deletions(v: &Value, prefix: &[String], out: &mut Vec<Vec<String>>) {
    if let Some(obj) = v.as_object() {
        for (k, val) in obj {
            let mut path = prefix.to_vec();
            path.push(k.clone());
            if val.is_null() {
                out.push(path);
            } else {
                collect_null_deletions(val, &path, out);
            }
        }
    }
}

/// Remove `path` from a TOML value tree; no-op when any segment is missing or
/// not a table.
pub fn delete_toml_path(v: &mut toml::Value, path: &[String]) {
    let Some((first, rest)) = path.split_first() else {
        return;
    };
    if let toml::Value::Table(t) = v {
        if rest.is_empty() {
            t.remove(first);
        } else if let Some(child) = t.get_mut(first) {
            delete_toml_path(child, rest);
        }
    }
}

/// Permission policy for [`atomic_replace`]; how the temp file's permissions
/// are set before rename.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermPolicy {
    /// The target may exist: its mode is preserved but never below owner-rw
    /// (0o600), because configs carry credentials; a tightened mode stays as-is, a
    /// loose one is floored up. When the target does not exist yet, the file
    /// is created 0o600 and owned by the running user.
    PreserveExisting,
    /// First write (wizard): no existing target; the caller checks first.
    /// Created 0o600; when run as root via sudo the file is additionally handed
    /// back to the invoking user (best-effort) so their next non-sudo run and
    /// editor can use it without chowning by hand.
    CreateNew,
}

/// Directory a config write lands in: the path's parent, or `.` for a bare
/// filename (`-c config.toml`), which means the process CWD. Split out from
/// [`atomic_replace`] so the resolution is testable without moving the process
/// cwd — tests run as threads in one process, so a cwd swap is visible to
/// every other test.
fn parent_dir_of(path: &Path) -> &Path {
    // An empty parent (bare filename like `config.toml`) means CWD, so fsync
    // that, don't skip it.
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// Atomically replace `path` with `content`: a unique temp file in the same
/// directory as the target, permissions applied to the TEMP before rename per
/// [`PermPolicy`], fsync of the file before rename, preservation of an
/// existing target's owner (fatal on failure), then rename + best-effort dir
/// fsync. This is the single shared implementation of the config-write
/// contract, so call sites cannot diverge on the details. Every write
/// enforces the 0o600 floor, fsyncs the directory even for relative paths
/// (`-c config.toml`), and fsyncs the file before the rename: a power loss
/// between the rename and the directory fsync could otherwise leave a
/// zero-length config.
///
/// `tag` distinguishes call sites in the temp name (`.{stem}.{tag}.{pid}.tmp`)
/// so concurrent writers from the same process (API PUTs) never collide. The
/// caller creates the parent directory; this function does not.
pub fn atomic_replace(
    path: &Path,
    content: &[u8],
    policy: PermPolicy,
    tag: &str,
) -> Result<(), String> {
    let dir = parent_dir_of(path);
    let stem = path
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_else(|| "config".to_string());
    let tmp = dir.join(format!(".{stem}.{tag}.{}.tmp", std::process::id()));

    // Create the temp with owner-only permissions up front: a crash mid-write
    // must not leave a world-readable config fragment behind.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("cannot create temp file {}: {e}", tmp.display()))?;
        write_and_sync(&mut f, &tmp, content)?;
    }
    #[cfg(not(unix))]
    {
        // Windows has no mode bits or owner semantics to enforce here; the
        // policy only drives unix chmod/chown behaviour, so consume it to keep
        // the signature uniform across platforms without a dead-param warning.
        let _ = policy;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| format!("cannot create temp file {}: {e}", tmp.display()))?;
        write_and_sync(&mut f, &tmp, content)?;
    }

    // Permissions and ownership on the temp before rename: a crash after the
    // swap must not expose a config with wrong permissions or a root-owned
    // capture of an operator's file.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        match std::fs::metadata(path) {
            Ok(meta) => {
                // Existing target: preserve the mode with an owner-rw floor
                // (a tightened mode stays as-is), and preserve ownership: a
                // sudo-run miner must not capture the operator's config as
                // root. A failed chown is fatal: the swap must not proceed
                // with a different owner.
                let floored = meta.permissions().mode() | 0o600;
                if let Err(e) =
                    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(floored))
                {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(format!("failed to set permissions on temp file: {e}"));
                }
                chown_path(&tmp, meta.uid(), meta.gid())?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match policy {
                PermPolicy::CreateNew => hand_back_to_sudo_invoker(&tmp),
                // First write: owned by the running user at 0o600.
                PermPolicy::PreserveExisting => {}
            },
            Err(e) => return Err(format!("cannot stat {}: {e}", path.display())),
        }
    }

    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("failed replacing config file: {e}"));
    }
    // Flush the rename to disk too, so the atomic swap itself survives power
    // loss (fsync of the directory entry). Best-effort: some filesystems do
    // not support it.
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Write `content` to a freshly created temp file and fsync it BEFORE the
/// caller renames: without the pre-rename fsync, a power loss right after the
/// rename can leave the target zero-length or partial (rename visible, data
/// blocks not), losing pool pass / api token / wallet. Cleans up `tmp` on any
/// failure.
fn write_and_sync(f: &mut std::fs::File, tmp: &Path, content: &[u8]) -> Result<(), String> {
    use std::io::Write;
    if let Err(e) = f.write_all(content) {
        let _ = std::fs::remove_file(tmp);
        return Err(format!("write failed: {e}"));
    }
    if let Err(e) = f.sync_all() {
        let _ = std::fs::remove_file(tmp);
        return Err(format!("fsync failed: {e}"));
    }
    Ok(())
}

/// chown `path` to uid/gid; a failure is fatal for the caller (the rename must
/// not proceed with a different owner) and cleans up the temp file.
#[cfg(unix)]
fn chown_path(path: &Path, uid: libc::uid_t, gid: libc::gid_t) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    let cpath = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| "non-utf8 temp path".to_string())?;
    if unsafe { libc::chown(cpath.as_ptr(), uid, gid) } != 0 {
        let _ = std::fs::remove_file(path);
        return Err(format!(
            "failed to preserve file owner (uid {uid}): {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

/// The uid/gid of the user who invoked `sudo`, when this process is running
/// as root via sudo: None for non-root runs and for a genuinely-root shell.
/// Plain `sudo` runs its child with real uid 0, so SUDO_UID, which sudo
/// always sets for the command it launches: is the reliable signal (an
/// euid-vs-uid comparison never fires). A genuinely-root shell has no
/// SUDO_UID; invoking root via sudo yields "0"; both mean nothing to hand
/// back.
#[cfg(unix)]
pub(crate) fn sudo_invoker() -> Option<(libc::uid_t, libc::gid_t)> {
    if unsafe { libc::geteuid() } != 0 {
        return None;
    }
    let Ok(sudo_uid) = std::env::var("SUDO_UID") else {
        return None; // genuinely running AS root; nothing to hand back.
    };
    if sudo_uid == "0" {
        return None;
    }
    let uid: libc::uid_t = sudo_uid.parse().unwrap_or(unsafe { libc::getuid() });
    // Prefer the invoking user's group (sudo sets it); fall back to a gid of
    // the same number, best-effort either way.
    let gid: libc::gid_t = std::env::var("SUDO_GID")
        .ok()
        .and_then(|g| g.parse().ok())
        .unwrap_or(uid as _);
    Some((uid, gid))
}

/// Best-effort hand-back of a freshly written file to the user who invoked
/// via sudo. Never fails over ownership (a wizard or log writer must not die
/// here); callers print any user-facing note themselves.
#[cfg(unix)]
pub(crate) fn hand_back_to_sudo_invoker(path: &Path) {
    let Some((uid, gid)) = sudo_invoker() else {
        return;
    };
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return; // NUL byte in a path: impossible on unix.
    };
    let _ = unsafe { libc::chown(c_path.as_ptr(), uid, gid) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_merge_preserves_mask_token_and_missing_keys() {
        let mut base: toml::Value = "password = \"real-secret\"\nother = 7\n".parse().unwrap();
        let overlay: toml::Value = "password = \"***\"\nnew_key = true\n".parse().unwrap();
        deep_merge_toml(&mut base, &overlay);
        assert_eq!(
            base["password"],
            toml::Value::String("real-secret".to_string())
        );
        assert_eq!(base["other"], toml::Value::Integer(7));
        assert_eq!(base["new_key"], toml::Value::Boolean(true));

        // A real (non-mask) value DOES overwrite.
        let mut base2: toml::Value = "password = \"old\"\n".parse().unwrap();
        let overlay2: toml::Value = "password = \"new\"\n".parse().unwrap();
        deep_merge_toml(&mut base2, &overlay2);
        assert_eq!(base2["password"], toml::Value::String("new".to_string()));

        // Nested tables merge key-by-key.
        let mut base3: toml::Value = "[a]\nx = 1\n".parse().unwrap();
        let overlay3: toml::Value = "[a]\ny = 2\n".parse().unwrap();
        deep_merge_toml(&mut base3, &overlay3);
        assert_eq!(base3["a"]["x"], toml::Value::Integer(1));
        assert_eq!(base3["a"]["y"], toml::Value::Integer(2));

        // Arrays replace wholesale.
        let mut base4: toml::Value = "list = [1, 2]\n".parse().unwrap();
        let overlay4: toml::Value = "list = [9]\n".parse().unwrap();
        deep_merge_toml(&mut base4, &overlay4);
        assert_eq!(base4["list"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn deep_merge_equal_length_arrays_of_tables_merge_element_wise() {
        // The `[[pool]]` masked-round-trip case: a GET /config (pass masked
        // to "***") PUT back must keep the real password on disk while
        // applying any real edits. Equal-length arrays recurse per element;
        // per-cell mask tokens keep the stored value.
        let mut base: toml::Value = r#"
[[pool]]
url = "a:3333"
pass = "real-a"

[[pool]]
url = "b:3333"
pass = "real-b"
"#
        .parse()
        .unwrap();
        let overlay: toml::Value = r#"
[[pool]]
url = "a:3333"
pass = "***"

[[pool]]
url = "CHANGED:3333"
pass = "***"
"#
        .parse()
        .unwrap();
        deep_merge_toml(&mut base, &overlay);
        let pools = base["pool"].as_array().unwrap();
        assert_eq!(pools[0]["pass"], toml::Value::String("real-a".to_string()));
        assert_eq!(pools[1]["pass"], toml::Value::String("real-b".to_string()));
        assert_eq!(
            pools[1]["url"],
            toml::Value::String("CHANGED:3333".to_string())
        );

        // A length change is an add/remove edit → wholesale replacement.
        let mut base2: toml::Value = "[[pool]]\nurl = \"a\"\n".parse().unwrap();
        let overlay2: toml::Value = "[[pool]]\nurl = \"a\"\n\n[[pool]]\nurl = \"b\"\n"
            .parse()
            .unwrap();
        deep_merge_toml(&mut base2, &overlay2);
        assert_eq!(base2["pool"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn json_to_toml_value_round_trips_scalars() {
        let jv: serde_json::Value =
            serde_json::from_str(r#"{"n":5,"f":1.5,"s":"x","b":true,"a":[1,2],"z":null}"#).unwrap();
        let tv = json_to_toml_value(&jv);
        assert_eq!(tv["n"], toml::Value::Integer(5));
        assert_eq!(tv["f"], toml::Value::Float(1.5));
        assert_eq!(tv["s"], toml::Value::String("x".to_string()));
        assert_eq!(tv["b"], toml::Value::Boolean(true));
        assert_eq!(tv["a"].as_array().unwrap().len(), 2);
        // Null → empty string (TOML has no null).
        assert_eq!(tv["z"], toml::Value::String(String::new()));
    }

    #[test]
    fn json_null_deletions_are_collected_by_path() {
        let jv: serde_json::Value =
            serde_json::from_str(r#"{"a":{"b":null,"c":1},"d":[null,2],"e":null}"#).unwrap();
        let mut out = Vec::new();
        collect_null_deletions(&jv, &[], &mut out);
        let paths: Vec<Vec<&str>> = out
            .iter()
            .map(|p| p.iter().map(String::as_str).collect())
            .collect();
        assert_eq!(paths, vec![vec!["a", "b"], vec!["e"]]);
    }

    #[test]
    fn delete_toml_path_removes_only_exact_paths() {
        let mut v: toml::Value = "[a]\nx = 1\ny = 2\n[b]\nz = 3\n".parse().unwrap();
        delete_toml_path(&mut v, &["a".to_string(), "x".to_string()]);
        assert!(v["a"].get("x").is_none());
        assert_eq!(v["a"]["y"], toml::Value::Integer(2));
        assert_eq!(v["b"]["z"], toml::Value::Integer(3));
        // Missing path is a no-op.
        delete_toml_path(&mut v, &["nope".to_string(), "x".to_string()]);
    }

    #[test]
    fn mask_secrets_masks_nonempty_and_leaves_empty() {
        let mut v = serde_json::json!({
            "pool": {"pass": "secret"},
            "email": {"password": ""},
            "api": {"token": "tok123"}
        });
        mask_secrets(&mut v, &[("pool", "pass"), ("email", "password")]);
        assert_eq!(v["pool"]["pass"], "***");
        assert_eq!(v["email"]["password"], ""); // empty stays empty
        assert_eq!(v["api"]["token"], "***");
    }

    #[derive(Debug, serde::Deserialize)]
    struct TestDoc {
        #[serde(default)]
        value: u32,
        /// Set by the post-parse hook: proves the hook ran before return.
        #[serde(skip_deserializing, default)]
        hooked: bool,
    }

    fn hook(doc: &mut TestDoc) {
        doc.hooked = true;
    }

    #[test]
    fn load_toml_file_returns_not_found_for_absent_path() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.toml");
        match load_toml_file::<TestDoc>(missing.to_str().unwrap(), hook) {
            LoadResult::NotFound => {}
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    #[test]
    fn load_toml_file_parses_and_runs_post_parse_hook() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "value = 42\n").unwrap();
        match load_toml_file::<TestDoc>(path.to_str().unwrap(), hook) {
            LoadResult::Loaded(doc) => {
                assert_eq!(doc.value, 42);
                assert!(doc.hooked, "post-parse hook must run before return");
            }
            other => panic!("expected Loaded, got {other:?}"),
        }
    }

    #[test]
    fn load_toml_file_reports_parse_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "value = \"\n").unwrap();
        match load_toml_file::<TestDoc>(path.to_str().unwrap(), hook) {
            LoadResult::Error(e) => assert!(e.starts_with("Failed to parse config"), "{e}"),
            other => panic!("expected Error, got {other:?}"),
        }
    }

    #[test]
    fn load_toml_file_reports_read_errors() {
        // A directory exists but cannot be read as a file: the read-error
        // arm (distinct from NotFound).
        let dir = tempfile::tempdir().unwrap();
        match load_toml_file::<TestDoc>(dir.path().to_str().unwrap(), hook) {
            LoadResult::Error(e) => assert!(e.starts_with("Failed to read config file"), "{e}"),
            other => panic!("expected Error, got {other:?}"),
        }
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn atomic_replace_creates_with_0600_when_absent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        atomic_replace(&path, b"a = 1\n", PermPolicy::PreserveExisting, "test").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a = 1\n");
        // No temp litter left behind (checked on every platform).
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
        #[cfg(unix)]
        assert_eq!(mode_of(&path), 0o600);
    }

    #[test]
    #[cfg(unix)] // PermissionsExt::from_mode; no mode bits on Windows.
    fn atomic_replace_preserves_mode_and_floors_loose_modes() {
        let dir = tempfile::tempdir().unwrap();
        // A loose existing mode is floored up to owner-rw...
        let loose = dir.path().join("loose.toml");
        std::fs::write(&loose, "old").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o400)).unwrap();
        atomic_replace(&loose, b"new", PermPolicy::PreserveExisting, "test").unwrap();
        assert_eq!(std::fs::read_to_string(&loose).unwrap(), "new");
        assert_eq!(mode_of(&loose), 0o600);
        // ...while a mode that already grants owner-rw is preserved as-is.
        let normal = dir.path().join("normal.toml");
        std::fs::write(&normal, "old").unwrap();
        std::fs::set_permissions(&normal, std::fs::Permissions::from_mode(0o644)).unwrap();
        atomic_replace(&normal, b"new", PermPolicy::PreserveExisting, "test").unwrap();
        assert_eq!(std::fs::read_to_string(&normal).unwrap(), "new");
        assert_eq!(mode_of(&normal), 0o644);
    }

    #[test]
    fn bare_filename_resolves_to_cwd_for_the_dir_fsync() {
        // A bare filename (empty parent) must resolve to CWD, so the dir fsync
        // is not skipped. Asserted on the resolution itself: proving it through
        // atomic_replace would mean set_current_dir, and the process cwd is
        // shared with every other test thread.
        assert_eq!(parent_dir_of(Path::new("rel.toml")), Path::new("."));
        assert_eq!(parent_dir_of(Path::new("./rel.toml")), Path::new("."));
        // A real parent is used as-is, absolute or relative.
        assert_eq!(
            parent_dir_of(Path::new("/etc/edgecase/config.toml")),
            Path::new("/etc/edgecase")
        );
        assert_eq!(
            parent_dir_of(Path::new("conf/config.toml")),
            Path::new("conf")
        );
    }

    #[test]
    fn atomic_replace_unique_temp_names_per_tag() {
        // Two call sites (tags) in the same process must not collide on a
        // shared temp path: write through both and confirm both land.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        atomic_replace(&path, b"one", PermPolicy::PreserveExisting, "sweep").unwrap();
        atomic_replace(&path, b"two", PermPolicy::PreserveExisting, "put.0").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two");
    }
}
