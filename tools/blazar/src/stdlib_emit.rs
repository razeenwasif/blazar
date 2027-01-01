//! Conditional safe Rust 2024 emission for Blazar's zero-dependency `std::*` modules.
//! Each `mod __blz_std_<name>` is emitted ONLY when referenced by the program.

pub(crate) fn emit_std_module(name: &str) -> &'static str {
    match name {
        "json" => MOD_JSON,
        "fs" => MOD_FS,
        "path" => MOD_PATH,
        "time" => MOD_TIME,
        "env" => MOD_ENV,
        "crypto" => MOD_CRYPTO,
        "log" => MOD_LOG,
        "net" => MOD_NET,
        "http" => MOD_HTTP,
        "cli" => MOD_CLI,
        "sync" => MOD_SYNC,
        "testing" => MOD_TESTING,
        _ => "",
    }
}

const MOD_FS: &str = r#"mod __blz_std_fs {
    use ::std::io::Write as _;
    pub fn read_to_string(p: impl AsRef<str>) -> Result<String, String> {
        ::std::fs::read_to_string(p.as_ref()).map_err(|e| e.to_string())
    }
    pub fn write_string(p: impl AsRef<str>, content: impl AsRef<str>) -> Result<(), String> {
        ::std::fs::write(p.as_ref(), content.as_ref()).map_err(|e| e.to_string())
    }
    pub fn append_string(p: impl AsRef<str>, content: impl AsRef<str>) -> Result<(), String> {
        ::std::fs::OpenOptions::new().create(true).append(true).open(p.as_ref())
            .and_then(|mut f| f.write_all(content.as_ref().as_bytes()))
            .map_err(|e| e.to_string())
    }
    pub fn exists(p: impl AsRef<str>) -> bool { ::std::path::Path::new(p.as_ref()).exists() }
    pub fn is_file(p: impl AsRef<str>) -> bool { ::std::path::Path::new(p.as_ref()).is_file() }
    pub fn is_dir(p: impl AsRef<str>) -> bool { ::std::path::Path::new(p.as_ref()).is_dir() }
    pub fn mkdir_all(p: impl AsRef<str>) -> Result<(), String> {
        ::std::fs::create_dir_all(p.as_ref()).map_err(|e| e.to_string())
    }
    pub fn remove_file(p: impl AsRef<str>) -> Result<(), String> {
        ::std::fs::remove_file(p.as_ref()).map_err(|e| e.to_string())
    }
    pub fn remove_dir_all(p: impl AsRef<str>) -> Result<(), String> {
        ::std::fs::remove_dir_all(p.as_ref()).map_err(|e| e.to_string())
    }
    pub fn read_dir(p: impl AsRef<str>) -> Result<Vec<String>, String> {
        let entries = ::std::fs::read_dir(p.as_ref()).map_err(|e| e.to_string())?;
        let mut names: Vec<String> = entries
            .filter_map(|e| e.ok().and_then(|x| x.file_name().into_string().ok()))
            .collect();
        names.sort();
        Ok(names)
    }
}

"#;

const MOD_PATH: &str = r#"mod __blz_std_path {
    pub fn join(a: impl AsRef<str>, b: impl AsRef<str>) -> String {
        ::std::path::Path::new(a.as_ref()).join(b.as_ref()).to_string_lossy().into_owned()
    }
    pub fn dirname(p: impl AsRef<str>) -> String {
        ::std::path::Path::new(p.as_ref()).parent().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default()
    }
    pub fn basename(p: impl AsRef<str>) -> String {
        ::std::path::Path::new(p.as_ref()).file_name().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default()
    }
    pub fn ext(p: impl AsRef<str>) -> String {
        ::std::path::Path::new(p.as_ref()).extension().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default()
    }
    pub fn is_abs(p: impl AsRef<str>) -> bool {
        ::std::path::Path::new(p.as_ref()).is_absolute()
    }
}

"#;

const MOD_TIME: &str = r#"mod __blz_std_time {
    static EPOCH: ::std::sync::OnceLock<::std::time::Instant> = ::std::sync::OnceLock::new();
    pub fn now_unix_ms() -> u64 {
        ::std::time::SystemTime::now()
            .duration_since(::std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64
    }
    pub fn monotonic_ms() -> u64 {
        EPOCH.get_or_init(::std::time::Instant::now).elapsed().as_millis() as u64
    }
    pub fn sleep_ms(ms: u64) {
        ::std::thread::sleep(::std::time::Duration::from_millis(ms));
    }
}

"#;

const MOD_ENV: &str = r#"mod __blz_std_env {
    pub fn get(k: impl AsRef<str>) -> Option<String> { ::std::env::var(k.as_ref()).ok() }
    pub fn get_or(k: impl AsRef<str>, fallback: impl AsRef<str>) -> String {
        ::std::env::var(k.as_ref()).unwrap_or_else(|_| fallback.as_ref().to_string())
    }
    pub fn temp_dir() -> String { ::std::env::temp_dir().to_string_lossy().into_owned() }
    pub fn cwd() -> Result<String, String> {
        ::std::env::current_dir().map(|p| p.to_string_lossy().into_owned()).map_err(|e| e.to_string())
    }
    pub fn os() -> String { ::std::env::consts::OS.to_string() }
    pub fn arch() -> String { ::std::env::consts::ARCH.to_string() }
}

"#;

const MOD_LOG: &str = r#"mod __blz_std_log {
    fn esc(s: &str) -> String {
        let mut out = String::with_capacity(s.len() + 2);
        out.push('"');
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                c => out.push(c),
            }
        }
        out.push('"');
        out
    }
    pub fn info(msg: impl AsRef<str>) { eprintln!("[INFO] {}", msg.as_ref()); }
    pub fn warn(msg: impl AsRef<str>) { eprintln!("[WARN] {}", msg.as_ref()); }
    pub fn error(msg: impl AsRef<str>) { eprintln!("[ERROR] {}", msg.as_ref()); }
    pub fn kv(level: impl AsRef<str>, msg: impl AsRef<str>, key: impl AsRef<str>, val: impl AsRef<str>) {
        eprintln!("{{\"level\":{},\"msg\":{},{}:{}}}", esc(level.as_ref()), esc(msg.as_ref()), esc(key.as_ref()), esc(val.as_ref()));
    }
}

"#;

const MOD_CRYPTO: &str = r#"mod __blz_std_crypto {
    fn sha256_raw(input: &[u8]) -> [u8; 32] {
        const K: [u32; 64] = [
            0x428a2f98,0x71374491,0xb5c0fbcf,0xe9b5dba5,0x3956c25b,0x59f111f1,0x923f82a4,0xab1c5ed5,
            0xd807aa98,0x12835b01,0x243185be,0x550c7dc3,0x72be5d74,0x80deb1fe,0x9bdc06a7,0xc19bf174,
            0xe49b69c1,0xefbe4786,0x0fc19dc6,0x240ca1cc,0x2de92c6f,0x4a7484aa,0x5cb0a9dc,0x76f988da,
            0x983e5152,0xa831c66d,0xb00327c8,0xbf597fc7,0xc6e00bf3,0xd5a79147,0x06ca6351,0x14292967,
            0x27b70a85,0x2e1b2138,0x4d2c6dfc,0x53380d13,0x650a7354,0x766a0abb,0x81c2c92e,0x92722c85,
            0xa2bfe8a1,0xa81a664b,0xc24b8b70,0xc76c51a3,0xd192e819,0xd6990624,0xf40e3585,0x106aa070,
            0x19a4c116,0x1e376c08,0x2748774c,0x34b0bcb5,0x391c0cb3,0x4ed8aa4a,0x5b9cca4f,0x682e6ff3,
            0x748f82ee,0x78a5636f,0x84c87814,0x8cc70208,0x90befffa,0xa4506ceb,0xbef9a3f7,0xc67178f2,
        ];
        let mut h: [u32; 8] = [0x6a09e667,0xbb67ae85,0x3c6ef372,0xa54ff53a,0x510e527f,0x9b05688c,0x1f83d9ab,0x5be0cd19];
        let bit_len = (input.len() as u64) * 8;
        let mut msg = input.to_vec();
        msg.push(0x80);
        while (msg.len() % 64) != 56 { msg.push(0); }
        msg.extend_from_slice(&bit_len.to_be_bytes());
        for chunk in msg.chunks_exact(64) {
            let mut w = [0u32; 64];
            for i in 0..16 { w[i] = u32::from_be_bytes([chunk[4*i], chunk[4*i+1], chunk[4*i+2], chunk[4*i+3]]); }
            for i in 16..64 {
                let s0 = w[i-15].rotate_right(7) ^ w[i-15].rotate_right(18) ^ (w[i-15] >> 3);
                let s1 = w[i-2].rotate_right(17) ^ w[i-2].rotate_right(19) ^ (w[i-2] >> 10);
                w[i] = w[i-16].wrapping_add(s0).wrapping_add(w[i-7]).wrapping_add(s1);
            }
            let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
            for i in 0..64 {
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ ((!e) & g);
                let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                let t2 = s0.wrapping_add(maj);
                hh = g; g = f; f = e; e = d.wrapping_add(t1);
                d = c; c = b; b = a; a = t1.wrapping_add(t2);
            }
            for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) { *slot = slot.wrapping_add(delta); }
        }
        let mut out = [0u8; 32];
        for (i, w) in h.iter().enumerate() { out[4*i..4*i+4].copy_from_slice(&w.to_be_bytes()); }
        out
    }
    fn to_hex(data: &[u8]) -> String {
        let mut out = String::with_capacity(data.len() * 2);
        for b in data { out.push_str(&format!("{b:02x}")); }
        out
    }
    pub fn sha256_hex(s: impl AsRef<str>) -> String { to_hex(&sha256_raw(s.as_ref().as_bytes())) }
    pub fn sha256_bytes_hex(b: Vec<u8>) -> String { to_hex(&sha256_raw(&b)) }
    pub fn hmac_sha256_hex(key: impl AsRef<str>, msg: impl AsRef<str>) -> String {
        let kb = key.as_ref().as_bytes();
        let mb = msg.as_ref().as_bytes();
        let mut block = [0u8; 64];
        if kb.len() > 64 { block[..32].copy_from_slice(&sha256_raw(kb)); } else { block[..kb.len()].copy_from_slice(kb); }
        let mut ipad = [0x36u8; 64]; let mut opad = [0x5cu8; 64];
        for i in 0..64 { ipad[i] ^= block[i]; opad[i] ^= block[i]; }
        let mut inner = Vec::with_capacity(64 + mb.len());
        inner.extend_from_slice(&ipad); inner.extend_from_slice(mb);
        let ih = sha256_raw(&inner);
        let mut outer = Vec::with_capacity(96);
        outer.extend_from_slice(&opad); outer.extend_from_slice(&ih);
        to_hex(&sha256_raw(&outer))
    }
    pub fn constant_time_eq(a: impl AsRef<str>, b: impl AsRef<str>) -> bool {
        let (ab, bb) = (a.as_ref().as_bytes(), b.as_ref().as_bytes());
        let mut diff = ab.len() ^ bb.len();
        for i in 0..ab.len().min(bb.len()) { diff |= usize::from(ab[i] ^ bb[i]); }
        diff == 0
    }
    pub fn hex_encode(data: Vec<u8>) -> String { to_hex(&data) }
    pub fn hex_decode(s: impl AsRef<str>) -> Result<Vec<u8>, String> {
        let bytes = s.as_ref().as_bytes();
        if bytes.len() % 2 != 0 { return Err("odd hex string length".into()); }
        let mut out = Vec::with_capacity(bytes.len() / 2);
        for pair in bytes.chunks_exact(2) {
            let hi = (pair[0] as char).to_digit(16).ok_or_else(|| "invalid hex digit".to_string())?;
            let lo = (pair[1] as char).to_digit(16).ok_or_else(|| "invalid hex digit".to_string())?;
            out.push(((hi << 4) | lo) as u8);
        }
        Ok(out)
    }
}

"#;

const MOD_NET: &str = r#"mod __blz_std_net {
    use ::std::io::{Read as _, Write as _};
    use ::std::net::{Shutdown, TcpListener, TcpStream};
    use ::std::time::Duration;
    pub fn bind_free_port() -> Result<u64, String> {
        TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .map(|a| u64::from(a.port()))
            .map_err(|e| e.to_string())
    }
    pub fn tcp_exchange(addr: impl AsRef<str>, payload: impl AsRef<str>) -> Result<String, String> {
        TcpStream::connect(addr.as_ref()).and_then(|mut s| {
            let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
            s.write_all(payload.as_ref().as_bytes())?;
            s.flush()?;
            let _ = s.shutdown(Shutdown::Write);
            let mut resp = String::new();
            s.read_to_string(&mut resp)?;
            Ok(resp)
        }).map_err(|e| e.to_string())
    }
    pub fn tcp_listen_once(addr: impl AsRef<str>, reply: impl AsRef<str>) -> Result<String, String> {
        TcpListener::bind(addr.as_ref()).and_then(|l| {
            let (mut s, _) = l.accept()?;
            let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
            let mut req = String::new();
            s.read_to_string(&mut req)?;
            s.write_all(reply.as_ref().as_bytes())?;
            s.flush()?;
            let _ = s.shutdown(Shutdown::Both);
            Ok(req)
        }).map_err(|e| e.to_string())
    }
}

"#;

const MOD_HTTP: &str = r#"mod __blz_std_http {
    use ::std::io::{Read as _, Write as _};
    use ::std::net::{Shutdown, TcpListener, TcpStream};
    use ::std::time::Duration;

    fn parse_url(url: &str) -> Result<(String, String), String> {
        let rest = url.strip_prefix("http://").ok_or_else(|| format!("unsupported URL `{url}`"))?;
        let (host_port, path) = match rest.find('/') { Some(i) => (&rest[..i], &rest[i..]), None => (rest, "/") };
        let addr = if host_port.contains(':') { host_port.to_string() } else { format!("{host_port}:80") };
        Ok((addr, path.to_string()))
    }

    fn read_msg(stream: &mut TcpStream) -> Result<(String, String), String> {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end = loop {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") { break pos; }
            let n = stream.read(&mut tmp).map_err(|e| e.to_string())?;
            if n == 0 { return Err("unexpected EOF before HTTP headers".into()); }
            buf.extend_from_slice(&tmp[..n]);
            if buf.len() > 1_048_576 { return Err("HTTP header exceeded 1 MiB".into()); }
        };
        let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
        let mut cl: Option<usize> = None;
        for line in head.lines().skip(1) {
            if let Some((k, v)) = line.split_once(':') && k.trim().eq_ignore_ascii_case("content-length") {
                cl = v.trim().parse::<usize>().ok();
            }
        }
        let mut body = buf[header_end + 4..].to_vec();
        if let Some(len) = cl {
            while body.len() < len {
                let n = stream.read(&mut tmp).map_err(|e| e.to_string())?;
                if n == 0 { break; }
                body.extend_from_slice(&tmp[..n]);
            }
            body.truncate(len);
        } else {
            let _ = stream.read_to_end(&mut body);
        }
        Ok((head, String::from_utf8_lossy(&body).into_owned()))
    }

    pub fn request(method: impl AsRef<str>, url: impl AsRef<str>, ct: impl AsRef<str>, body: impl AsRef<str>) -> Result<(u64, String), String> {
        let (addr, path) = parse_url(url.as_ref())?;
        let mut s = TcpStream::connect(&addr).map_err(|e| format!("connect `{addr}`: {e}"))?;
        let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
        let _ = s.set_write_timeout(Some(Duration::from_secs(10)));
        let b = body.as_ref();
        let mut req = format!("{} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n", method.as_ref());
        if !ct.as_ref().is_empty() { req.push_str(&format!("Content-Type: {}\r\n", ct.as_ref())); }
        req.push_str(&format!("Content-Length: {}\r\n\r\n{b}", b.len()));
        s.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
        let _ = s.flush();
        let (head, resp_body) = read_msg(&mut s)?;
        let status = head.lines().next().and_then(|l| l.split_whitespace().nth(1))
            .and_then(|x| x.parse::<u64>().ok()).ok_or_else(|| "malformed HTTP status".to_string())?;
        Ok((status, resp_body))
    }

    pub fn get(url: impl AsRef<str>) -> Result<(u64, String), String> { request("GET", url, "", "") }
    pub fn post_json(url: impl AsRef<str>, body: impl AsRef<str>) -> Result<(u64, String), String> { request("POST", url, "application/json", body) }

    pub fn serve_once(addr: impl AsRef<str>, status: u64, ct: impl AsRef<str>, resp_body: impl AsRef<str>) -> Result<(String, String, String), String> {
        let listener = TcpListener::bind(addr.as_ref()).map_err(|e| format!("bind `{}`: {e}", addr.as_ref()))?;
        let (mut s, _) = listener.accept().map_err(|e| e.to_string())?;
        let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
        let (head, req_body) = read_msg(&mut s)?;
        let first = head.lines().next().unwrap_or("");
        let mut parts = first.split_whitespace();
        let method = parts.next().unwrap_or("").to_string();
        let path = parts.next().unwrap_or("/").to_string();
        let reason = match status { 200 => "OK", 201 => "Created", 204 => "No Content", 400 => "Bad Request", 404 => "Not Found", 500 => "Internal Server Error", _ => "OK" };
        let ctype = if ct.as_ref().is_empty() { "text/plain; charset=utf-8" } else { ct.as_ref() };
        let rb = resp_body.as_ref();
        let resp = format!("HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{rb}", rb.len());
        s.write_all(resp.as_bytes()).map_err(|e| e.to_string())?;
        let _ = s.flush();
        let _ = s.shutdown(Shutdown::Both);
        Ok((method, path, req_body))
    }
}

"#;

const MOD_JSON: &str = concat!(
    r#"mod __blz_std_json {
    #[derive(Clone, Debug)]
    enum JV { Null, Bool(bool), Int(i64), RawNum(String), Str(String), Arr(Vec<JV>), Obj(Vec<(String, JV)>) }
    struct P<'a> { b: &'a [u8], i: usize, d: usize }
    impl<'a> P<'a> {
        fn ws(&mut self) { while self.i < self.b.len() && matches!(self.b[self.i], b' '|b'\t'|b'\n'|b'\r') { self.i += 1; } }
        fn val(&mut self) -> Result<JV, String> {
            self.ws();
            if self.i >= self.b.len() { return Err("unexpected EOF".into()); }
            if self.d >= 64 { return Err("JSON depth limit".into()); }
            match self.b[self.i] {
                b'n' => { if self.b[self.i..].starts_with(b"null") { self.i += 4; Ok(JV::Null) } else { Err("bad null".into()) } }
                b't' => { if self.b[self.i..].starts_with(b"true") { self.i += 4; Ok(JV::Bool(true)) } else { Err("bad true".into()) } }
                b'f' => { if self.b[self.i..].starts_with(b"false") { self.i += 5; Ok(JV::Bool(false)) } else { Err("bad false".into()) } }
                b'"' => Ok(JV::Str(self.str()?)),
                b'[' => {
                    self.d += 1; self.i += 1; self.ws();
                    let mut arr = Vec::new();
                    if self.i < self.b.len() && self.b[self.i] == b']' { self.i += 1; self.d -= 1; return Ok(JV::Arr(arr)); }
                    loop {
                        arr.push(self.val()?); self.ws();
                        if self.i < self.b.len() && self.b[self.i] == b',' { self.i += 1; continue; }
                        if self.i < self.b.len() && self.b[self.i] == b']' { self.i += 1; self.d -= 1; return Ok(JV::Arr(arr)); }
                        return Err("expected `,` or `]`".into());
                    }
                }
                b'{' => {
                    self.d += 1; self.i += 1; self.ws();
                    let mut obj = Vec::new();
                    if self.i < self.b.len() && self.b[self.i] == b'}' { self.i += 1; self.d -= 1; return Ok(JV::Obj(obj)); }
                    loop {
                        self.ws();
                        let k = self.str()?; self.ws();
                        if self.i >= self.b.len() || self.b[self.i] != b':' { return Err("expected `:`".into()); }
                        self.i += 1;
                        let v = self.val()?; obj.push((k, v)); self.ws();
                        if self.i < self.b.len() && self.b[self.i] == b',' { self.i += 1; continue; }
                        if self.i < self.b.len() && self.b[self.i] == b'}' { self.i += 1; self.d -= 1; return Ok(JV::Obj(obj)); }
                        return Err("expected `,` or `}`".into());
                    }
                }
                b'-' | b'0'..=b'9' => self.num(),
                _ => Err("unexpected JSON token".into()),
            }
        }
"#,
    r#"        fn str(&mut self) -> Result<String, String> {
            if self.i >= self.b.len() || self.b[self.i] != b'"' { return Err("expected `\"`".into()); }
            self.i += 1;
            let mut out = String::new();
            while self.i < self.b.len() {
                let c = self.b[self.i]; self.i += 1;
                if c == b'"' { return Ok(out); }
                if c < 0x20 { return Err("unescaped control char".into()); }
                if c == b'\\' {
                    if self.i >= self.b.len() { return Err("truncated escape".into()); }
                    let e = self.b[self.i]; self.i += 1;
                    match e {
                        b'"' => out.push('"'), b'\\' => out.push('\\'), b'/' => out.push('/'),
                        b'b' => out.push('\x08'), b'f' => out.push('\x0c'), b'n' => out.push('\n'),
                        b'r' => out.push('\r'), b't' => out.push('\t'),
                        b'u' => {
                            if self.i + 4 > self.b.len() { return Err("short \\u".into()); }
                            let hex = ::std::str::from_utf8(&self.b[self.i..self.i+4]).map_err(|_| "bad utf8")?;
                            let code = u32::from_str_radix(hex, 16).map_err(|_| "bad \\u hex")?;
                            self.i += 4;
                            out.push(char::from_u32(code).ok_or("invalid scalar")?);
                        }
                        _ => return Err("bad escape".into()),
                    }
                } else if c < 0x80 { out.push(c as char); }
                else {
                    let start = self.i - 1;
                    let s = ::std::str::from_utf8(&self.b[start..]).map_err(|_| "invalid utf8")?;
                    let ch = s.chars().next().ok_or("eof")?;
                    self.i = start + ch.len_utf8();
                    out.push(ch);
                }
            }
            Err("unterminated string".into())
        }
        fn num(&mut self) -> Result<JV, String> {
            let start = self.i;
            if self.b[self.i] == b'-' { self.i += 1; }
            if self.i >= self.b.len() || !self.b[self.i].is_ascii_digit() { return Err("bad number".into()); }
            if self.b[self.i] == b'0' { self.i += 1; } else { while self.i < self.b.len() && self.b[self.i].is_ascii_digit() { self.i += 1; } }
            let mut is_float = false;
            if self.i < self.b.len() && self.b[self.i] == b'.' {
                is_float = true; self.i += 1;
                if self.i >= self.b.len() || !self.b[self.i].is_ascii_digit() { return Err("bad fraction".into()); }
                while self.i < self.b.len() && self.b[self.i].is_ascii_digit() { self.i += 1; }
            }
            if self.i < self.b.len() && matches!(self.b[self.i], b'e'|b'E') {
                is_float = true; self.i += 1;
                if self.i < self.b.len() && matches!(self.b[self.i], b'+'|b'-') { self.i += 1; }
                if self.i >= self.b.len() || !self.b[self.i].is_ascii_digit() { return Err("bad exponent".into()); }
                while self.i < self.b.len() && self.b[self.i].is_ascii_digit() { self.i += 1; }
            }
            let raw = ::std::str::from_utf8(&self.b[start..self.i]).map_err(|_| "bad utf8")?;
            if !is_float && let Ok(n) = raw.parse::<i64>() { Ok(JV::Int(n)) } else { Ok(JV::RawNum(raw.to_string())) }
        }
    }
    fn parse(s: &str) -> Result<JV, String> {
        let mut p = P { b: s.as_bytes(), i: 0, d: 0 };
        let v = p.val()?; p.ws();
        if p.i != p.b.len() { return Err("trailing JSON characters".into()); }
        Ok(v)
    }
    fn esc_str(s: &str, out: &mut String) {
        out.push('"');
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""), '\\' => out.push_str("\\\\"),
                '\x08' => out.push_str("\\b"), '\x0c' => out.push_str("\\f"),
                '\n' => out.push_str("\\n"), '\r' => out.push_str("\\r"), '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                c => out.push(c),
            }
        }
        out.push('"');
    }
    fn fmt_jv(v: &JV, out: &mut String) {
        match v {
            JV::Null => out.push_str("null"),
            JV::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            JV::Int(n) => out.push_str(&n.to_string()),
            JV::RawNum(r) => out.push_str(r),
            JV::Str(s) => esc_str(s, out),
            JV::Arr(a) => { out.push('['); for (i, x) in a.iter().enumerate() { if i > 0 { out.push(','); } fmt_jv(x, out); } out.push(']'); }
            JV::Obj(o) => { out.push('{'); for (i, (k, x)) in o.iter().enumerate() { if i > 0 { out.push(','); } esc_str(k, out); out.push(':'); fmt_jv(x, out); } out.push('}'); }
        }
    }
    fn lookup<'a>(v: &'a JV, key: &str) -> Option<&'a JV> {
        let mut cur = v;
        for seg in key.split('.') {
            match cur { JV::Obj(es) => cur = es.iter().find(|(k, _)| k == seg).map(|(_, x)| x)?, _ => return None }
        }
        Some(cur)
    }
    pub fn is_valid(s: impl AsRef<str>) -> bool { parse(s.as_ref()).is_ok() }
    pub fn minify(s: impl AsRef<str>) -> Result<String, String> { let v = parse(s.as_ref())?; let mut out = String::new(); fmt_jv(&v, &mut out); Ok(out) }
    pub fn encode_string(s: impl AsRef<str>) -> String { let mut out = String::new(); esc_str(s.as_ref(), &mut out); out }
    pub fn get_string(s: impl AsRef<str>, key: impl AsRef<str>) -> Option<String> { match lookup(&parse(s.as_ref()).ok()?, key.as_ref())? { JV::Str(x) => Some(x.clone()), _ => None } }
    pub fn get_i64(s: impl AsRef<str>, key: impl AsRef<str>) -> Option<i64> { match lookup(&parse(s.as_ref()).ok()?, key.as_ref())? { JV::Int(n) => Some(*n), _ => None } }
    pub fn get_bool(s: impl AsRef<str>, key: impl AsRef<str>) -> Option<bool> { match lookup(&parse(s.as_ref()).ok()?, key.as_ref())? { JV::Bool(b) => Some(*b), _ => None } }
    pub fn array_len(s: impl AsRef<str>) -> Option<u64> { match parse(s.as_ref()).ok()? { JV::Arr(a) => Some(a.len() as u64), _ => None } }
    pub fn array_get_string(s: impl AsRef<str>, idx: u64) -> Option<String> { match parse(s.as_ref()).ok()? { JV::Arr(a) => match a.get(idx as usize)? { JV::Str(x) => Some(x.clone()), _ => None }, _ => None } }
}

"#
);

const MOD_CLI: &str = r#"mod __blz_std_cli {
    use ::std::io::Read as _;
    fn raw_args() -> Vec<String> { ::std::env::args().skip(1).collect() }
    fn find_flag(args: &[String], name: &str) -> Option<String> {
        let peq = format!("--{name}=");
        let exact = format!("--{name}");
        for (i, a) in args.iter().enumerate() {
            if let Some(v) = a.strip_prefix(&peq) { return Some(v.to_string()); }
            if a == &exact { return args.get(i + 1).cloned(); }
        }
        None
    }
    pub fn args() -> Vec<String> { raw_args() }
    pub fn arg(idx: u64) -> Option<String> { raw_args().get(idx as usize).cloned() }
    pub fn program_name() -> String { ::std::env::args().next().unwrap_or_else(|| "blazar".into()) }
    pub fn flag(name: impl AsRef<str>) -> Option<String> { find_flag(&raw_args(), name.as_ref()) }
    pub fn flag_or(name: impl AsRef<str>, fb: impl AsRef<str>) -> String {
        find_flag(&raw_args(), name.as_ref()).unwrap_or_else(|| fb.as_ref().to_string())
    }
    pub fn has_flag(name: impl AsRef<str>) -> bool {
        let a = raw_args();
        let exact = format!("--{}", name.as_ref());
        let peq = format!("--{}=", name.as_ref());
        a.iter().any(|x| x == &exact || x.starts_with(&peq))
    }
    pub fn stdin_read_line() -> Option<String> {
        let mut buf = String::new();
        match ::std::io::stdin().read_line(&mut buf) {
            Ok(0) | Err(_) => None,
            Ok(_) => {
                while buf.ends_with('\n') || buf.ends_with('\r') { buf.pop(); }
                Some(buf)
            }
        }
    }
    pub fn stdin_read_all() -> Result<String, String> {
        let mut buf = String::new();
        ::std::io::stdin().read_to_string(&mut buf).map(|_| buf).map_err(|e| e.to_string())
    }
}

"#;

const MOD_SYNC: &str = r#"mod __blz_std_sync {
    pub fn available_parallelism() -> u64 {
        ::std::thread::available_parallelism().map(|n| n.get() as u64).unwrap_or(1)
    }
    pub fn yield_now() { ::std::thread::yield_now(); }
}

"#;

const MOD_TESTING: &str = r#"mod __blz_std_testing {
    use ::std::cell::RefCell;
    use ::std::collections::{BTreeMap, BTreeSet, VecDeque};

    #[derive(Default)]
    struct TapeState {
        bytes: Vec<u8>,
        cursor: usize,
        max_read: usize,
        used: bool,
    }
    impl TapeState {
        fn reset(&mut self, bytes: Vec<u8>) {
            self.bytes = bytes;
            self.cursor = 0;
            self.max_read = 0;
            self.used = false;
        }
        fn next_byte(&mut self) -> u8 {
            self.used = true;
            let b = self.bytes.get(self.cursor).copied().unwrap_or(0);
            self.cursor = self.cursor.saturating_add(1);
            if self.cursor > self.max_read { self.max_read = self.cursor; }
            b
        }
        fn next_u64(&mut self) -> u64 {
            let mut buf = [0u8; 8];
            for s in &mut buf { *s = self.next_byte(); }
            u64::from_le_bytes(buf)
        }
        fn next_i64(&mut self) -> i64 {
            let mut buf = [0u8; 8];
            for s in &mut buf { *s = self.next_byte(); }
            i64::from_le_bytes(buf)
        }
        fn next_range(&mut self, lo: u64, hi: u64) -> u64 {
            if hi <= lo { self.used = true; return lo; }
            let span = hi - lo;
            if span == u64::MAX { self.next_u64() } else { lo + (self.next_u64() % (span + 1)) }
        }
        fn next_bytes(&mut self, max_len: u64) -> Vec<u8> {
            let cap = max_len.min(4096);
            let len = if cap == 0 {
                self.used = true;
                0usize
            } else if cap <= 255 {
                ((self.next_byte() as u64) % (cap + 1)) as usize
            } else {
                self.next_range(0, cap) as usize
            };
            let mut out = Vec::with_capacity(len);
            for _ in 0..len { out.push(self.next_byte()); }
            out
        }
    }

    struct ModelExp {
        max_states: usize,
        max_depth: usize,
        visited: BTreeSet<String>,
        queue: VecDeque<(String, usize, Vec<String>)>,
        cur_depth: usize,
        cur_trace: Vec<String>,
        truncated: bool,
    }
    impl ModelExp {
        fn new(init: String, max_states: u64, max_depth: u64) -> Self {
            let mut visited = BTreeSet::new();
            let mut queue = VecDeque::new();
            visited.insert(init.clone());
            queue.push_back((init, 0, Vec::new()));
            Self {
                max_states: (max_states as usize).clamp(1, 200_000),
                max_depth: (max_depth as usize).min(256),
                visited,
                queue,
                cur_depth: 0,
                cur_trace: Vec::new(),
                truncated: false,
            }
        }
        fn pop(&mut self) -> Option<String> {
            let (k, d, t) = self.queue.pop_front()?;
            self.cur_depth = d;
            self.cur_trace = t;
            Some(k)
        }
        fn push(&mut self, next: String, label: String) -> bool {
            if self.visited.contains(&next) { return false; }
            let nd = self.cur_depth + 1;
            if nd > self.max_depth || self.visited.len() >= self.max_states {
                self.truncated = true;
                return false;
            }
            self.visited.insert(next.clone());
            let mut tr = self.cur_trace.clone();
            tr.push(label);
            self.queue.push_back((next, nd, tr));
            true
        }
    }

    #[derive(Default)]
    struct ModelReg { next_id: u64, map: BTreeMap<u64, ModelExp> }

    thread_local! {
        static TAPE: RefCell<TapeState> = RefCell::new(TapeState::default());
        static MODELS: RefCell<ModelReg> = RefCell::new(ModelReg::default());
    }

    fn __blz_splitmix64(mut z: u64) -> u64 {
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn __blz_generate_case_bytes(seed: u64, case_idx: u64, len: usize) -> Vec<u8> {
        let s0 = __blz_splitmix64(seed ^ 0x9e37_79b9_7f4a_7c15);
        let c0 = __blz_splitmix64(case_idx.wrapping_add(1).wrapping_mul(0xbf58_476d_1ce4_e5b9));
        let mut state = s0.wrapping_add(c0);
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let word = __blz_splitmix64(state);
            for b in word.to_le_bytes() { if out.len() < len { out.push(b); } }
        }
        out
    }

    pub fn __blz_encode_token(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(4 + bytes.len() * 2);
        out.push_str("bt1_");
        for &b in bytes { out.push_str(&format!("{b:02x}")); }
        out
    }

    pub fn __blz_decode_token(token: &str) -> Result<Vec<u8>, String> {
        let trimmed = token.trim();
        let Some(hex) = trimmed.strip_prefix("bt1_") else {
            return Err(format!("invalid replay token `{trimmed}`"));
        };
        if hex.len() % 2 != 0 || hex.len() / 2 > 65536 {
            return Err(format!("invalid replay token length `{trimmed}`"));
        }
        let nib = |b: u8| match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        };
        let raw = hex.as_bytes();
        let mut out = Vec::with_capacity(raw.len() / 2);
        let mut i = 0;
        while i < raw.len() {
            let hi = nib(raw[i]).ok_or_else(|| format!("invalid hex in `{trimmed}`"))?;
            let lo = nib(raw[i + 1]).ok_or_else(|| format!("invalid hex in `{trimmed}`"))?;
            out.push((hi << 4) | lo);
            i += 2;
        }
        Ok(out)
    }

    pub fn __blz_reset(bytes: Vec<u8>) {
        TAPE.with(|t| t.borrow_mut().reset(bytes));
        MODELS.with(|m| { let mut r = m.borrow_mut(); r.next_id = 0; r.map.clear(); });
    }
    pub fn __blz_was_used() -> bool { TAPE.with(|t| t.borrow().used) }
    pub fn __blz_consumed() -> Vec<u8> {
        TAPE.with(|t| { let b = t.borrow(); let n = b.max_read.min(b.bytes.len()); b.bytes[..n].to_vec() })
    }

    pub fn tape_u64() -> u64 { TAPE.with(|t| t.borrow_mut().next_u64()) }
    pub fn tape_i64() -> i64 { TAPE.with(|t| t.borrow_mut().next_i64()) }
    pub fn tape_bool() -> bool { TAPE.with(|t| (t.borrow_mut().next_byte() & 1) == 1) }
    pub fn tape_range(lo: u64, hi: u64) -> u64 { TAPE.with(|t| t.borrow_mut().next_range(lo, hi)) }
    pub fn tape_bytes(max_len: u64) -> Vec<u8> { TAPE.with(|t| t.borrow_mut().next_bytes(max_len)) }
    pub fn tape_ascii_str(max_len: u64) -> String {
        let raw = tape_bytes(max_len);
        raw.into_iter().map(|b| (32 + (b % 95)) as char).collect()
    }
    pub fn tape_load_token(token: impl AsRef<str>) -> Result<(), String> {
        let bytes = __blz_decode_token(token.as_ref())?;
        TAPE.with(|t| { let mut b = t.borrow_mut(); b.reset(bytes); });
        Ok(())
    }
    pub fn tape_load_seed(seed: u64) {
        let bytes = __blz_generate_case_bytes(seed, 0, 256);
        TAPE.with(|t| { let mut b = t.borrow_mut(); b.reset(bytes); });
    }
    pub fn tape_token() -> String { __blz_encode_token(&__blz_consumed()) }

    pub fn model_new(init_key: impl AsRef<str>, max_states: u64, max_depth: u64) -> u64 {
        MODELS.with(|m| {
            let mut r = m.borrow_mut();
            r.next_id += 1;
            let id = r.next_id;
            r.map.insert(id, ModelExp::new(init_key.as_ref().to_string(), max_states, max_depth));
            id
        })
    }
    pub fn model_pop(id: u64) -> Option<String> {
        MODELS.with(|m| m.borrow_mut().map.get_mut(&id).and_then(ModelExp::pop))
    }
    pub fn model_push(id: u64, next_key: impl AsRef<str>, label: impl AsRef<str>) -> bool {
        MODELS.with(|m| {
            m.borrow_mut().map.get_mut(&id).is_some_and(|e| e.push(next_key.as_ref().to_string(), label.as_ref().to_string()))
        })
    }
    pub fn model_depth(id: u64) -> u64 {
        MODELS.with(|m| m.borrow().map.get(&id).map(|e| e.cur_depth as u64).unwrap_or(0))
    }
    pub fn model_visited(id: u64) -> u64 {
        MODELS.with(|m| m.borrow().map.get(&id).map(|e| e.visited.len() as u64).unwrap_or(0))
    }
    pub fn model_trace(id: u64) -> Vec<String> {
        MODELS.with(|m| m.borrow().map.get(&id).map(|e| e.cur_trace.clone()).unwrap_or_default())
    }
    pub fn model_truncated(id: u64) -> bool {
        MODELS.with(|m| m.borrow().map.get(&id).map(|e| e.truncated).unwrap_or(false))
    }
    pub fn model_fail(id: u64, msg: impl AsRef<str>) {
        let summary = MODELS.with(|m| {
            if let Some(e) = m.borrow().map.get(&id) {
                let tr = if e.cur_trace.is_empty() { "<initial>".to_string() } else { e.cur_trace.join(" -> ") };
                format!("model invariant failed: {} (depth={}, visited={}, trace=[{tr}])", msg.as_ref(), e.cur_depth, e.visited.len())
            } else {
                format!("model invariant failed: {}", msg.as_ref())
            }
        });
        panic!("{summary}");
    }
}

"#;
