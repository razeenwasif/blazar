//! Phase 2: Batteries-included zero-dependency Blazar Standard Library (`std::*`).
//!
//! Modules: `json`, `fs`, `path`, `time`, `env`, `crypto`, `log`, `net`, `http`.
//! Single source of truth for static signatures (`generics_check`), built-in
//! interpreter execution (`interp`), and conditional safe Rust 2024 emission (`stdlib_emit`).

use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::generics::GType;
use crate::interp::Value;
use crate::json::JsonValue;

/// Closed capability vocabulary for `blazar.toml` `[package].caps = [...]` ceilings (T1.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Capability {
    Fs,
    Net,
    Env,
    Clock,
    Stdout,
    Threads,
}

impl Capability {
    pub const ALL: &'static [Capability] = &[
        Capability::Fs,
        Capability::Net,
        Capability::Env,
        Capability::Clock,
        Capability::Stdout,
        Capability::Threads,
    ];

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "fs" => Some(Self::Fs),
            "net" => Some(Self::Net),
            "env" => Some(Self::Env),
            "clock" => Some(Self::Clock),
            "stdout" => Some(Self::Stdout),
            "threads" => Some(Self::Threads),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fs => "fs",
            Self::Net => "net",
            Self::Env => "env",
            Self::Clock => "clock",
            Self::Stdout => "stdout",
            Self::Threads => "threads",
        }
    }
}

impl std::fmt::Display for Capability {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

pub(crate) fn format_caps(caps: &BTreeSet<Capability>) -> String {
    caps.iter()
        .map(|c| c.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn std_module_required_cap(module: &str) -> Option<Capability> {
    match module {
        "fs" => Some(Capability::Fs),
        "net" | "http" => Some(Capability::Net),
        "env" | "cli" => Some(Capability::Env),
        "time" => Some(Capability::Clock),
        "log" => Some(Capability::Stdout),
        "sync" => Some(Capability::Threads),
        // Always pure: json, path, crypto
        _ => None,
    }
}

pub const STD_MODULES: &[&str] = &[
    "json", "fs", "path", "time", "env", "crypto", "log", "net", "http", "cli", "sync", "testing",
];

pub(crate) fn is_std_module(name: &str) -> bool {
    STD_MODULES.contains(&name)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StdParam {
    /// Accepts either `&str` or `String` seamlessly (like Go's `string`).
    StrLike,
    Exact(GType),
}

impl StdParam {
    pub(crate) fn matches(&self, got: &GType) -> bool {
        match self {
            StdParam::StrLike => matches!(got, GType::Str | GType::String),
            StdParam::Exact(t) => t == got,
        }
    }

    pub(crate) fn expected_hint(&self) -> Option<GType> {
        match self {
            StdParam::StrLike => None,
            StdParam::Exact(t) => Some(t.clone()),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct StdFnSig {
    pub(crate) params: Vec<StdParam>,
    pub(crate) ret: GType,
    pub(crate) required_cap: Option<Capability>,
}

fn res_ty(ok: GType) -> GType {
    GType::Result(Box::new(ok), Box::new(GType::String))
}

pub(crate) fn lookup_std_fn(module: &str, func: &str) -> Option<StdFnSig> {
    use StdParam::{Exact, StrLike};
    let required_cap = std_module_required_cap(module);
    let sig = |params: Vec<StdParam>, ret: GType| {
        Some(StdFnSig {
            params,
            ret,
            required_cap,
        })
    };
    match (module, func) {
        // std::json
        ("json", "is_valid") => sig(vec![StrLike], GType::Bool),
        ("json", "minify") => sig(vec![StrLike], res_ty(GType::String)),
        ("json", "encode_string") => sig(vec![StrLike], GType::String),
        ("json", "get_string") => sig(
            vec![StrLike, StrLike],
            GType::Option(Box::new(GType::String)),
        ),
        ("json", "get_i64") => sig(vec![StrLike, StrLike], GType::Option(Box::new(GType::I64))),
        ("json", "get_bool") => sig(vec![StrLike, StrLike], GType::Option(Box::new(GType::Bool))),
        ("json", "array_len") => sig(vec![StrLike], GType::Option(Box::new(GType::U64))),
        ("json", "array_get_string") => sig(
            vec![StrLike, Exact(GType::U64)],
            GType::Option(Box::new(GType::String)),
        ),

        // std::fs
        ("fs", "read_to_string") => sig(vec![StrLike], res_ty(GType::String)),
        ("fs", "write_string") => sig(vec![StrLike, StrLike], res_ty(GType::Unit)),
        ("fs", "append_string") => sig(vec![StrLike, StrLike], res_ty(GType::Unit)),
        ("fs", "exists") => sig(vec![StrLike], GType::Bool),
        ("fs", "is_file") => sig(vec![StrLike], GType::Bool),
        ("fs", "is_dir") => sig(vec![StrLike], GType::Bool),
        ("fs", "mkdir_all") => sig(vec![StrLike], res_ty(GType::Unit)),
        ("fs", "remove_file") => sig(vec![StrLike], res_ty(GType::Unit)),
        ("fs", "remove_dir_all") => sig(vec![StrLike], res_ty(GType::Unit)),
        ("fs", "read_dir") => sig(vec![StrLike], res_ty(GType::Vec(Box::new(GType::String)))),

        // std::path
        ("path", "join") => sig(vec![StrLike, StrLike], GType::String),
        ("path", "dirname") => sig(vec![StrLike], GType::String),
        ("path", "basename") => sig(vec![StrLike], GType::String),
        ("path", "ext") => sig(vec![StrLike], GType::String),
        ("path", "is_abs") => sig(vec![StrLike], GType::Bool),

        // std::time
        ("time", "now_unix_ms") => sig(vec![], GType::U64),
        ("time", "monotonic_ms") => sig(vec![], GType::U64),
        ("time", "sleep_ms") => sig(vec![Exact(GType::U64)], GType::Unit),

        // std::env
        ("env", "get") => sig(vec![StrLike], GType::Option(Box::new(GType::String))),
        ("env", "get_or") => sig(vec![StrLike, StrLike], GType::String),
        ("env", "temp_dir") => sig(vec![], GType::String),
        ("env", "cwd") => sig(vec![], res_ty(GType::String)),
        ("env", "os") => sig(vec![], GType::String),
        ("env", "arch") => sig(vec![], GType::String),

        // std::crypto
        ("crypto", "sha256_hex") => sig(vec![StrLike], GType::String),
        ("crypto", "sha256_bytes_hex") => sig(vec![Exact(GType::Bytes)], GType::String),
        ("crypto", "hmac_sha256_hex") => sig(vec![StrLike, StrLike], GType::String),
        ("crypto", "constant_time_eq") => sig(vec![StrLike, StrLike], GType::Bool),
        ("crypto", "hex_encode") => sig(vec![Exact(GType::Bytes)], GType::String),
        ("crypto", "hex_decode") => sig(vec![StrLike], res_ty(GType::Bytes)),

        // std::log
        ("log", "info") => sig(vec![StrLike], GType::Unit),
        ("log", "warn") => sig(vec![StrLike], GType::Unit),
        ("log", "error") => sig(vec![StrLike], GType::Unit),
        ("log", "kv") => sig(vec![StrLike, StrLike, StrLike, StrLike], GType::Unit),

        // std::net
        ("net", "tcp_exchange") => sig(vec![StrLike, StrLike], res_ty(GType::String)),
        ("net", "tcp_listen_once") => sig(vec![StrLike, StrLike], res_ty(GType::String)),
        ("net", "bind_free_port") => sig(vec![], res_ty(GType::U64)),

        // std::http
        ("http", "get") => sig(
            vec![StrLike],
            res_ty(GType::Tuple(vec![GType::U64, GType::String])),
        ),
        ("http", "post_json") => sig(
            vec![StrLike, StrLike],
            res_ty(GType::Tuple(vec![GType::U64, GType::String])),
        ),
        ("http", "request") => sig(
            vec![StrLike, StrLike, StrLike, StrLike],
            res_ty(GType::Tuple(vec![GType::U64, GType::String])),
        ),
        ("http", "serve_once") => sig(
            vec![StrLike, Exact(GType::U64), StrLike, StrLike],
            res_ty(GType::Tuple(vec![
                GType::String,
                GType::String,
                GType::String,
            ])),
        ),
        // std::cli
        ("cli", "args") => sig(vec![], GType::Vec(Box::new(GType::String))),
        ("cli", "arg") => sig(
            vec![Exact(GType::U64)],
            GType::Option(Box::new(GType::String)),
        ),
        ("cli", "program_name") => sig(vec![], GType::String),
        ("cli", "flag") => sig(vec![StrLike], GType::Option(Box::new(GType::String))),
        ("cli", "flag_or") => sig(vec![StrLike, StrLike], GType::String),
        ("cli", "has_flag") => sig(vec![StrLike], GType::Bool),
        ("cli", "stdin_read_line") => sig(vec![], GType::Option(Box::new(GType::String))),
        ("cli", "stdin_read_all") => sig(vec![], res_ty(GType::String)),

        // std::sync
        ("sync", "available_parallelism") => sig(vec![], GType::U64),
        ("sync", "yield_now") => sig(vec![], GType::Unit),

        // std::testing (always pure; allowed under `caps = []`)
        ("testing", "tape_u64") => sig(vec![], GType::U64),
        ("testing", "tape_i64") => sig(vec![], GType::I64),
        ("testing", "tape_bool") => sig(vec![], GType::Bool),
        ("testing", "tape_range") => sig(vec![Exact(GType::U64), Exact(GType::U64)], GType::U64),
        ("testing", "tape_bytes") => sig(vec![Exact(GType::U64)], GType::Bytes),
        ("testing", "tape_ascii_str") => sig(vec![Exact(GType::U64)], GType::String),
        ("testing", "tape_load_token") => sig(vec![StrLike], res_ty(GType::Unit)),
        ("testing", "tape_load_seed") => sig(vec![Exact(GType::U64)], GType::Unit),
        ("testing", "tape_token") => sig(vec![], GType::String),
        ("testing", "model_new") => sig(
            vec![StrLike, Exact(GType::U64), Exact(GType::U64)],
            GType::U64,
        ),
        ("testing", "model_pop") => sig(
            vec![Exact(GType::U64)],
            GType::Option(Box::new(GType::String)),
        ),
        ("testing", "model_push") => sig(vec![Exact(GType::U64), StrLike, StrLike], GType::Bool),
        ("testing", "model_depth") => sig(vec![Exact(GType::U64)], GType::U64),
        ("testing", "model_visited") => sig(vec![Exact(GType::U64)], GType::U64),
        ("testing", "model_trace") => sig(
            vec![Exact(GType::U64)],
            GType::Vec(Box::new(GType::String)),
        ),
        ("testing", "model_truncated") => sig(vec![Exact(GType::U64)], GType::Bool),
        ("testing", "model_fail") => sig(vec![Exact(GType::U64), StrLike], GType::Unit),
        _ => None,
    }
}

static MONO_EPOCH: OnceLock<Instant> = OnceLock::new();

fn arg_str(args: &[Value], i: usize) -> Result<&str, String> {
    match args.get(i) {
        Some(Value::Str(s)) => Ok(s.as_str()),
        other => Err(format!("std arg {i}: expected string, got {other:?}")),
    }
}

fn arg_u64(args: &[Value], i: usize) -> Result<u64, String> {
    match args.get(i) {
        Some(Value::U64(n)) => Ok(*n),
        other => Err(format!("std arg {i}: expected u64, got {other:?}")),
    }
}

fn arg_bytes(args: &[Value], i: usize) -> Result<&[u8], String> {
    match args.get(i) {
        Some(Value::Bytes(b)) => Ok(b.as_slice()),
        other => Err(format!("std arg {i}: expected Bytes, got {other:?}")),
    }
}

fn val_ok(v: Value) -> Value {
    Value::Result(Ok(Box::new(v)))
}
fn val_err(e: impl Into<String>) -> Value {
    Value::Result(Err(Box::new(Value::Str(e.into()))))
}

fn json_lookup<'a>(val: &'a JsonValue, key: &str) -> Option<&'a JsonValue> {
    let mut cur = val;
    for seg in key.split('.') {
        match cur {
            JsonValue::Object(entries) => {
                cur = entries.get(seg)?;
            }
            _ => return None,
        }
    }
    Some(cur)
}

pub(crate) fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (input.len() as u64) * 8;
    let mut msg = input.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = [0u8; 32];
    for (i, w) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&w.to_be_bytes());
    }
    out
}

fn hex_encode_bytes(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len() * 2);
    for b in data {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn hex_decode_str(s: &str) -> Result<Vec<u8>, String> {
    if !s.len().is_multiple_of(2) {
        return Err("odd hex string length".into());
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = (pair[0] as char)
            .to_digit(16)
            .ok_or_else(|| "invalid hex digit".to_string())?;
        let lo = (pair[1] as char)
            .to_digit(16)
            .ok_or_else(|| "invalid hex digit".to_string())?;
        out.push(((hi << 4) | lo) as u8);
    }
    Ok(out)
}

fn hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        let digest = sha256_bytes(key);
        block[..32].copy_from_slice(&digest);
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= block[i];
        opad[i] ^= block[i];
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(msg);
    let inner_hash = sha256_bytes(&inner);
    let mut outer = Vec::with_capacity(96);
    outer.extend_from_slice(&opad);
    outer.extend_from_slice(&inner_hash);
    hex_encode_bytes(&sha256_bytes(&outer))
}

fn parse_http_url(url: &str) -> Result<(String, String), String> {
    let rest = url.strip_prefix("http://").ok_or_else(|| {
        format!("unsupported URL `{url}` (only `http://` is supported in zero-dep std::http)")
    })?;
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let addr = if host_port.contains(':') {
        host_port.to_string()
    } else {
        format!("{host_port}:80")
    };
    Ok((addr, path.to_string()))
}

fn read_http_message(stream: &mut TcpStream) -> Result<(String, String), String> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let n = stream
            .read(&mut tmp)
            .map_err(|e| format!("read error: {e}"))?;
        if n == 0 {
            return Err("unexpected EOF before HTTP headers completed".into());
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > 1_048_576 {
            return Err("HTTP header exceeded 1 MiB".into());
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut content_len: Option<usize> = None;
    for line in head.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            content_len = v.trim().parse::<usize>().ok();
        }
    }
    let mut body = buf[header_end + 4..].to_vec();
    if let Some(cl) = content_len {
        while body.len() < cl {
            let n = stream
                .read(&mut tmp)
                .map_err(|e| format!("read body error: {e}"))?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&tmp[..n]);
        }
        body.truncate(cl);
    } else {
        let _ = stream.read_to_end(&mut body);
    }
    Ok((head, String::from_utf8_lossy(&body).into_owned()))
}

fn eval_http_request(
    method: &str,
    url: &str,
    content_type: &str,
    body: &str,
) -> Result<(u64, String), String> {
    let (addr, path) = parse_http_url(url)?;
    let mut stream = TcpStream::connect(&addr).map_err(|e| format!("connect `{addr}`: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    if !content_type.is_empty() {
        req.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    req.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("write request: {e}"))?;
    let _ = stream.flush();
    let (head, resp_body) = read_http_message(&mut stream)?;
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| format!("malformed HTTP status line: `{head}`"))?;
    Ok((status, resp_body))
}

fn eval_http_serve_once(
    addr: &str,
    status: u64,
    content_type: &str,
    resp_body: &str,
) -> Result<(String, String, String), String> {
    let listener = TcpListener::bind(addr).map_err(|e| format!("bind `{addr}`: {e}"))?;
    let (mut stream, _) = listener.accept().map_err(|e| format!("accept: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let (head, req_body) = read_http_message(&mut stream)?;
    let first = head.lines().next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("/").to_string();
    let reason = match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "OK",
    };
    let ct = if content_type.is_empty() {
        "text/plain; charset=utf-8"
    } else {
        content_type
    };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
        resp_body.len()
    );
    stream
        .write_all(resp.as_bytes())
        .map_err(|e| format!("write response: {e}"))?;
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Both);
    Ok((method, path, req_body))
}

pub(crate) fn eval_std_call(module: &str, func: &str, args: &[Value]) -> Result<Value, String> {
    match module {
        "json" => eval_std_json(func, args),
        "fs" => eval_std_fs(func, args),
        "path" => eval_std_path(func, args),
        "time" => eval_std_time(func, args),
        "env" => eval_std_env(func, args),
        "crypto" => eval_std_crypto(func, args),
        "log" => eval_std_log(func, args),
        "net" => eval_std_net(func, args),
        "http" => eval_std_http(func, args),
        "cli" => eval_std_cli(func, args),
        "sync" => eval_std_sync(func, args),
        "testing" => crate::testing::eval_std_testing(func, args),
        _ => Err(format!("unknown std module `std::{module}`")),
    }
}

fn eval_std_json(func: &str, args: &[Value]) -> Result<Value, String> {
    match func {
        "is_valid" => Ok(Value::Bool(crate::json::parse(arg_str(args, 0)?).is_ok())),
        "minify" => Ok(match crate::json::parse(arg_str(args, 0)?) {
            Ok(v) => val_ok(Value::Str(v.to_json_string())),
            Err(e) => val_err(e),
        }),
        "encode_string" => Ok(Value::Str(
            JsonValue::Str(arg_str(args, 0)?.to_string()).to_json_string(),
        )),
        "get_string" => {
            let Ok(v) = crate::json::parse(arg_str(args, 0)?) else {
                return Ok(Value::Option(None));
            };
            Ok(Value::Option(json_lookup(&v, arg_str(args, 1)?).and_then(
                |x| match x {
                    JsonValue::Str(s) => Some(Box::new(Value::Str(s.clone()))),
                    _ => None,
                },
            )))
        }
        "get_i64" => {
            let Ok(v) = crate::json::parse(arg_str(args, 0)?) else {
                return Ok(Value::Option(None));
            };
            Ok(Value::Option(json_lookup(&v, arg_str(args, 1)?).and_then(
                |x| match x {
                    JsonValue::Int(n) => Some(Box::new(Value::I64(*n))),
                    _ => None,
                },
            )))
        }
        "get_bool" => {
            let Ok(v) = crate::json::parse(arg_str(args, 0)?) else {
                return Ok(Value::Option(None));
            };
            Ok(Value::Option(json_lookup(&v, arg_str(args, 1)?).and_then(
                |x| match x {
                    JsonValue::Bool(b) => Some(Box::new(Value::Bool(*b))),
                    _ => None,
                },
            )))
        }
        "array_len" => {
            let Ok(JsonValue::Array(arr)) = crate::json::parse(arg_str(args, 0)?) else {
                return Ok(Value::Option(None));
            };
            Ok(Value::Option(Some(Box::new(Value::U64(arr.len() as u64)))))
        }
        "array_get_string" => {
            let Ok(JsonValue::Array(arr)) = crate::json::parse(arg_str(args, 0)?) else {
                return Ok(Value::Option(None));
            };
            let idx = arg_u64(args, 1)? as usize;
            Ok(Value::Option(arr.get(idx).and_then(|x| match x {
                JsonValue::Str(s) => Some(Box::new(Value::Str(s.clone()))),
                _ => None,
            })))
        }
        _ => Err(format!("unknown std::json::{func}")),
    }
}

fn eval_std_fs(func: &str, args: &[Value]) -> Result<Value, String> {
    match func {
        "read_to_string" => Ok(match fs::read_to_string(arg_str(args, 0)?) {
            Ok(s) => val_ok(Value::Str(s)),
            Err(e) => val_err(e.to_string()),
        }),
        "write_string" => Ok(match fs::write(arg_str(args, 0)?, arg_str(args, 1)?) {
            Ok(()) => val_ok(Value::Unit),
            Err(e) => val_err(e.to_string()),
        }),
        "append_string" => {
            let path = arg_str(args, 0)?;
            let content = arg_str(args, 1)?;
            Ok(
                match fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .and_then(|mut f| f.write_all(content.as_bytes()))
                {
                    Ok(()) => val_ok(Value::Unit),
                    Err(e) => val_err(e.to_string()),
                },
            )
        }
        "exists" => Ok(Value::Bool(Path::new(arg_str(args, 0)?).exists())),
        "is_file" => Ok(Value::Bool(Path::new(arg_str(args, 0)?).is_file())),
        "is_dir" => Ok(Value::Bool(Path::new(arg_str(args, 0)?).is_dir())),
        "mkdir_all" => Ok(match fs::create_dir_all(arg_str(args, 0)?) {
            Ok(()) => val_ok(Value::Unit),
            Err(e) => val_err(e.to_string()),
        }),
        "remove_file" => Ok(match fs::remove_file(arg_str(args, 0)?) {
            Ok(()) => val_ok(Value::Unit),
            Err(e) => val_err(e.to_string()),
        }),
        "remove_dir_all" => Ok(match fs::remove_dir_all(arg_str(args, 0)?) {
            Ok(()) => val_ok(Value::Unit),
            Err(e) => val_err(e.to_string()),
        }),
        "read_dir" => Ok(match fs::read_dir(arg_str(args, 0)?) {
            Ok(entries) => {
                let mut names: Vec<String> = entries
                    .filter_map(|e| e.ok().and_then(|x| x.file_name().into_string().ok()))
                    .collect();
                names.sort();
                val_ok(Value::Vec(names.into_iter().map(Value::Str).collect()))
            }
            Err(e) => val_err(e.to_string()),
        }),
        _ => Err(format!("unknown std::fs::{func}")),
    }
}

fn eval_std_path(func: &str, args: &[Value]) -> Result<Value, String> {
    match func {
        "join" => Ok(Value::Str(
            Path::new(arg_str(args, 0)?)
                .join(arg_str(args, 1)?)
                .to_string_lossy()
                .into_owned(),
        )),
        "dirname" => Ok(Value::Str(
            Path::new(arg_str(args, 0)?)
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
        )),
        "basename" => Ok(Value::Str(
            Path::new(arg_str(args, 0)?)
                .file_name()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
        )),
        "ext" => Ok(Value::Str(
            Path::new(arg_str(args, 0)?)
                .extension()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
        )),
        "is_abs" => Ok(Value::Bool(Path::new(arg_str(args, 0)?).is_absolute())),
        _ => Err(format!("unknown std::path::{func}")),
    }
}

fn eval_std_time(func: &str, args: &[Value]) -> Result<Value, String> {
    match func {
        "now_unix_ms" => Ok(Value::U64(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        )),
        "monotonic_ms" => Ok(Value::U64(
            MONO_EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64,
        )),
        "sleep_ms" => {
            std::thread::sleep(Duration::from_millis(arg_u64(args, 0)?));
            Ok(Value::Unit)
        }
        _ => Err(format!("unknown std::time::{func}")),
    }
}

fn eval_std_env(func: &str, args: &[Value]) -> Result<Value, String> {
    match func {
        "get" => Ok(Value::Option(
            std::env::var(arg_str(args, 0)?)
                .ok()
                .map(|s| Box::new(Value::Str(s))),
        )),
        "get_or" => Ok(Value::Str(
            std::env::var(arg_str(args, 0)?)
                .unwrap_or_else(|_| arg_str(args, 1).unwrap_or("").to_string()),
        )),
        "temp_dir" => Ok(Value::Str(
            std::env::temp_dir().to_string_lossy().into_owned(),
        )),
        "cwd" => Ok(match std::env::current_dir() {
            Ok(p) => val_ok(Value::Str(p.to_string_lossy().into_owned())),
            Err(e) => val_err(e.to_string()),
        }),
        "os" => Ok(Value::Str(std::env::consts::OS.to_string())),
        "arch" => Ok(Value::Str(std::env::consts::ARCH.to_string())),
        _ => Err(format!("unknown std::env::{func}")),
    }
}

fn eval_std_crypto(func: &str, args: &[Value]) -> Result<Value, String> {
    match func {
        "sha256_hex" => Ok(Value::Str(hex_encode_bytes(&sha256_bytes(
            arg_str(args, 0)?.as_bytes(),
        )))),
        "sha256_bytes_hex" => Ok(Value::Str(hex_encode_bytes(&sha256_bytes(arg_bytes(
            args, 0,
        )?)))),
        "hmac_sha256_hex" => Ok(Value::Str(hmac_sha256_hex(
            arg_str(args, 0)?.as_bytes(),
            arg_str(args, 1)?.as_bytes(),
        ))),
        "constant_time_eq" => {
            let a = arg_str(args, 0)?.as_bytes();
            let b = arg_str(args, 1)?.as_bytes();
            let mut diff = a.len() ^ b.len();
            for i in 0..a.len().min(b.len()) {
                diff |= usize::from(a[i] ^ b[i]);
            }
            Ok(Value::Bool(diff == 0))
        }
        "hex_encode" => Ok(Value::Str(hex_encode_bytes(arg_bytes(args, 0)?))),
        "hex_decode" => Ok(match hex_decode_str(arg_str(args, 0)?) {
            Ok(bs) => val_ok(Value::Bytes(bs)),
            Err(e) => val_err(e),
        }),
        _ => Err(format!("unknown std::crypto::{func}")),
    }
}

fn eval_std_log(func: &str, args: &[Value]) -> Result<Value, String> {
    match func {
        "info" => {
            eprintln!("[INFO] {}", arg_str(args, 0)?);
            Ok(Value::Unit)
        }
        "warn" => {
            eprintln!("[WARN] {}", arg_str(args, 0)?);
            Ok(Value::Unit)
        }
        "error" => {
            eprintln!("[ERROR] {}", arg_str(args, 0)?);
            Ok(Value::Unit)
        }
        "kv" => {
            let lvl = JsonValue::Str(arg_str(args, 0)?.to_string()).to_json_string();
            let msg = JsonValue::Str(arg_str(args, 1)?.to_string()).to_json_string();
            let k = JsonValue::Str(arg_str(args, 2)?.to_string()).to_json_string();
            let v = JsonValue::Str(arg_str(args, 3)?.to_string()).to_json_string();
            eprintln!("{{\"level\":{lvl},\"msg\":{msg},{k}:{v}}}");
            Ok(Value::Unit)
        }
        _ => Err(format!("unknown std::log::{func}")),
    }
}

fn eval_std_net(func: &str, args: &[Value]) -> Result<Value, String> {
    match func {
        "bind_free_port" => Ok(
            match TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()) {
                Ok(a) => val_ok(Value::U64(u64::from(a.port()))),
                Err(e) => val_err(e.to_string()),
            },
        ),
        "tcp_exchange" => {
            let addr = arg_str(args, 0)?;
            let payload = arg_str(args, 1)?;
            let res = TcpStream::connect(addr).and_then(|mut s| {
                let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
                s.write_all(payload.as_bytes())?;
                s.flush()?;
                let _ = s.shutdown(Shutdown::Write);
                let mut resp = String::new();
                s.read_to_string(&mut resp)?;
                Ok(resp)
            });
            Ok(match res {
                Ok(r) => val_ok(Value::Str(r)),
                Err(e) => val_err(e.to_string()),
            })
        }
        "tcp_listen_once" => {
            let addr = arg_str(args, 0)?;
            let reply = arg_str(args, 1)?;
            let res = TcpListener::bind(addr).and_then(|l| {
                let (mut s, _) = l.accept()?;
                let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
                let mut req = String::new();
                s.read_to_string(&mut req)?;
                s.write_all(reply.as_bytes())?;
                s.flush()?;
                let _ = s.shutdown(Shutdown::Both);
                Ok(req)
            });
            Ok(match res {
                Ok(r) => val_ok(Value::Str(r)),
                Err(e) => val_err(e.to_string()),
            })
        }
        _ => Err(format!("unknown std::net::{func}")),
    }
}

fn eval_std_http(func: &str, args: &[Value]) -> Result<Value, String> {
    match func {
        "get" => Ok(match eval_http_request("GET", arg_str(args, 0)?, "", "") {
            Ok((st, body)) => val_ok(Value::Tuple(vec![Value::U64(st), Value::Str(body)])),
            Err(e) => val_err(e),
        }),
        "post_json" => Ok(
            match eval_http_request(
                "POST",
                arg_str(args, 0)?,
                "application/json",
                arg_str(args, 1)?,
            ) {
                Ok((st, body)) => val_ok(Value::Tuple(vec![Value::U64(st), Value::Str(body)])),
                Err(e) => val_err(e),
            },
        ),
        "request" => Ok(
            match eval_http_request(
                arg_str(args, 0)?,
                arg_str(args, 1)?,
                arg_str(args, 2)?,
                arg_str(args, 3)?,
            ) {
                Ok((st, body)) => val_ok(Value::Tuple(vec![Value::U64(st), Value::Str(body)])),
                Err(e) => val_err(e),
            },
        ),
        "serve_once" => Ok(
            match eval_http_serve_once(
                arg_str(args, 0)?,
                arg_u64(args, 1)?,
                arg_str(args, 2)?,
                arg_str(args, 3)?,
            ) {
                Ok((m, p, b)) => val_ok(Value::Tuple(vec![
                    Value::Str(m),
                    Value::Str(p),
                    Value::Str(b),
                ])),
                Err(e) => val_err(e),
            },
        ),
        _ => Err(format!("unknown std::http::{func}")),
    }
}

std::thread_local! {
    static INTERP_CLI_ARGS: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

pub fn set_interp_cli_args(args: Option<Vec<String>>) {
    INTERP_CLI_ARGS.with(|slot| *slot.borrow_mut() = args);
}

pub(crate) fn snapshot_interp_cli_args() -> Option<Vec<String>> {
    INTERP_CLI_ARGS.with(|slot| slot.borrow().clone())
}

fn current_cli_args() -> Vec<String> {
    INTERP_CLI_ARGS.with(|slot| {
        if let Some(a) = slot.borrow().as_ref() {
            return a.clone();
        }
        std::env::args().skip(1).collect()
    })
}

fn find_flag_value(args: &[String], name: &str) -> Option<String> {
    let prefix_eq = format!("--{name}=");
    let exact = format!("--{name}");
    let mut i = 0;
    while i < args.len() {
        if let Some(v) = args[i].strip_prefix(&prefix_eq) {
            return Some(v.to_string());
        }
        if args[i] == exact {
            return args.get(i + 1).cloned();
        }
        i += 1;
    }
    None
}

fn eval_std_cli(func: &str, args: &[Value]) -> Result<Value, String> {
    let cli_args = current_cli_args();
    match func {
        "args" => Ok(Value::Vec(cli_args.into_iter().map(Value::Str).collect())),
        "arg" => {
            let idx = arg_u64(args, 0)? as usize;
            Ok(Value::Option(
                cli_args.get(idx).cloned().map(|s| Box::new(Value::Str(s))),
            ))
        }
        "program_name" => Ok(Value::Str(
            std::env::args().next().unwrap_or_else(|| "blazar".into()),
        )),
        "flag" => Ok(Value::Option(
            find_flag_value(&cli_args, arg_str(args, 0)?).map(|s| Box::new(Value::Str(s))),
        )),
        "flag_or" => {
            let name = arg_str(args, 0)?;
            let fb = arg_str(args, 1)?;
            Ok(Value::Str(
                find_flag_value(&cli_args, name).unwrap_or_else(|| fb.to_string()),
            ))
        }
        "has_flag" => {
            let name = arg_str(args, 0)?;
            let exact = format!("--{name}");
            let prefix_eq = format!("--{name}=");
            Ok(Value::Bool(
                cli_args
                    .iter()
                    .any(|a| a == &exact || a.starts_with(&prefix_eq)),
            ))
        }
        "stdin_read_line" => {
            let mut buf = String::new();
            match std::io::stdin().read_line(&mut buf) {
                Ok(0) | Err(_) => Ok(Value::Option(None)),
                Ok(_) => {
                    while buf.ends_with('\n') || buf.ends_with('\r') {
                        buf.pop();
                    }
                    Ok(Value::Option(Some(Box::new(Value::Str(buf)))))
                }
            }
        }
        "stdin_read_all" => {
            let mut buf = String::new();
            Ok(match std::io::stdin().read_to_string(&mut buf) {
                Ok(_) => val_ok(Value::Str(buf)),
                Err(e) => val_err(e.to_string()),
            })
        }
        _ => Err(format!("unknown std::cli::{func}")),
    }
}

fn eval_std_sync(func: &str, _args: &[Value]) -> Result<Value, String> {
    match func {
        "available_parallelism" => Ok(Value::U64(
            std::thread::available_parallelism()
                .map(|n| n.get() as u64)
                .unwrap_or(1),
        )),
        "yield_now" => {
            std::thread::yield_now();
            Ok(Value::Unit)
        }
        _ => Err(format!("unknown std::sync::{func}")),
    }
}
