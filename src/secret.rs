//! Passwords and keys in store.json, encrypted for this Windows account (DPAPI): a copied file is useless elsewhere.
//! For `#[serde(with = "crate::secret")]`. Plain values of older stores are read as they are and encrypted by the next save.

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Deserializer, Serializer};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

const PREFIX: &str = "dpapi:";

pub fn serialize<S: Serializer>(v: &str, s: S) -> Result<S::Ok, S::Error> {
    // Already encrypted: a value this account could not decrypt, kept for the one that can.
    if v.is_empty() || v.starts_with(PREFIX) {
        return s.serialize_str(v);
    }
    if let Some(e) = CACHE.lock().ok().and_then(|c| c.get(v).cloned()) {
        return s.serialize_str(&e);
    }
    let Some(b) = dpapi(v.as_bytes(), true) else { return s.serialize_str(v) }; // losing the password would be worse
    let e = format!("{PREFIX}{}", STANDARD.encode(b));
    remember(v, &e);
    s.serialize_str(&e)
}

/// Plain value -> its encrypted form. The whole store is written on every change, and DPAPI takes about 0.5 ms a value.
static CACHE: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Mutex::default);

fn remember(plain: &str, encrypted: &str) {
    if let Some(mut c) = CACHE.lock().ok().filter(|_| plain.len() <= 512) {
        if c.len() >= 20_000 {
            c.clear();
        }
        c.insert(plain.into(), encrypted.into());
    }
}

pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let v = String::deserialize(d)?;
    let plain = v.strip_prefix(PREFIX).and_then(|b| STANDARD.decode(b).ok()).and_then(|b| dpapi(&b, false)).and_then(|b| String::from_utf8(b).ok());
    Ok(match plain {
        Some(p) => {
            remember(&p, &v);
            p
        }
        None => v,
    })
}

#[cfg(windows)]
fn dpapi(data: &[u8], protect: bool) -> Option<Vec<u8>> {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    #[repr(C)]
    struct Blob {
        len: u32,
        data: *mut u8,
    }
    #[link(name = "crypt32")]
    extern "system" {
        fn CryptProtectData(input: *const Blob, description: *const u16, entropy: *const Blob, reserved: *const c_void, prompt: *const c_void, flags: u32, out: *mut Blob) -> i32;
        fn CryptUnprotectData(input: *const Blob, description: *mut *mut u16, entropy: *const Blob, reserved: *const c_void, prompt: *const c_void, flags: u32, out: *mut Blob) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(p: *mut c_void) -> *mut c_void;
    }
    const UI_FORBIDDEN: u32 = 1;

    let input = Blob { len: u32::try_from(data.len()).ok()?, data: data.as_ptr() as *mut u8 };
    let mut out = Blob { len: 0, data: null_mut() };
    // SAFETY: `input` points at `data`, which outlives the call and is only read; on success Windows allocates `out`, which is
    // copied and then freed once with LocalFree as documented.
    unsafe {
        let ok = if protect {
            CryptProtectData(&input, null(), null(), null(), null(), UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, null_mut(), null(), null(), null(), UI_FORBIDDEN, &mut out)
        };
        if ok == 0 || out.data.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(out.data, out.len as usize).to_vec();
        LocalFree(out.data.cast());
        Some(v)
    }
}

#[cfg(not(windows))]
fn dpapi(_data: &[u8], _protect: bool) -> Option<Vec<u8>> {
    None
}

#[cfg(all(test, windows))]
mod tests {
    use crate::model::{Proxy, ProxyKind, Settings, Store};

    #[test]
    fn secrets_are_encrypted_on_disk_only() {
        let mut st = Store::fresh();
        st.sessions[0].proxy = Proxy { kind: ProxyKind::Http, password: "hasło-ą1".into(), change_ip_url: "https://p.example/?token=tok-1".into(), ..Default::default() };
        st.settings = Settings { ipqs_key: "key-1".into(), ..Default::default() };
        st.proxy_list = "1.2.3.4:80:bob:list-pw".into();
        let t = serde_json::to_string(&st).unwrap();
        for s in ["hasło-ą1", "tok-1", "key-1", "list-pw"] {
            assert!(!t.contains(s), "{s} is readable in the file");
        }
        let back: Store = serde_json::from_str(&t).unwrap();
        assert!(back.sessions[0].proxy == st.sessions[0].proxy);
        assert_eq!((back.settings.ipqs_key.as_str(), back.proxy_list.as_str()), ("key-1", "1.2.3.4:80:bob:list-pw"));
    }

    #[test]
    fn plain_and_foreign_values_survive() {
        let p: Proxy = serde_json::from_str(r#"{"password":"old plain"}"#).unwrap();
        assert_eq!(p.password, "old plain", "stores of older versions");
        let foreign = r#"{"password":"dpapi:AAAA"}"#;
        let p: Proxy = serde_json::from_str(foreign).unwrap();
        assert!(serde_json::to_string(&p).unwrap().contains(r#""dpapi:AAAA""#), "kept for the account that can read it");
    }
}
