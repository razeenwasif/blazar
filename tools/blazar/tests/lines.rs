use blazar::compile;
use std::{fs, process::Command};

#[test]
fn generated_lines_run() {
    let source = concat!(
        include_str!("../examples/sse.blz"),
        include_str!("../examples/stream.blz"),
        "lines tiny { split_lf(3); decode_strict; }",
        "lines odd { split_lf(257); decode_strict; }",
        "lines FooConfig { split_lf(64); decode_strict; }",
        "struct Foo { region config { dirty: bool } }",
        "\nlines raw { decode_lossy; split_lf; }"
    );
    let mut code = compile(source).unwrap();
    code.push_str(
        r#"
fn main() {
    use stream::{Decoder, Stop};
    let mut pending = String::new();
    let mut seen = Vec::new();
    feed(&mut pending, b"data: \n: ping\nda", |_| panic!());
    feed(&mut pending, b"ta: hi\r\nrest", |s| seen.push(s.to_owned()));
    assert_eq!(seen, ["hi"]);
    assert_eq!(pending, "rest");
    raw(&mut pending, b"\n\n", |s| seen.push(s.to_owned()));
    assert_eq!(seen, ["hi", "rest", ""]);
    assert!(pending.is_empty());

    let input = "data: 🌊é\r\n:skip\n data: 好 \n\ndata: tail".as_bytes();
    for i in 0..=input.len() {
        for j in i..=input.len() {
            let mut d = Decoder::default();
            let mut seen = Vec::new();
            for part in [&input[..i], &input[i..j], &input[j..]] {
                d.feed(part, || false, |s| seen.push(s.to_owned())).unwrap();
            }
            assert_eq!(seen, ["🌊é", "好"]);
            assert_eq!(d.pending_len(), 10);
            d.finish(|| false).unwrap();
            assert_eq!(d.pending_len(), 0);
            assert_eq!(d.feed(b"", || false, |_| panic!()), Err(Stop::Closed));
        }
    }
    let mut odd = odd::Decoder::default();
    odd.feed(b"direct\n", || false, |_| {}).unwrap();
    assert_eq!(odd.pending_capacity(), 0);
    for (additional, capacity) in [(1,64),(63,64),(1,128),(64,256),(128,257)] {
        odd.feed(&vec![b'x'; additional], || false, |_| panic!()).unwrap();
        assert_eq!(odd.pending_capacity(), capacity);
    }
    odd.feed(b"\nx", || false, |line| assert_eq!(line.len(), 257)).unwrap();
    assert_eq!((odd.pending_len(), odd.pending_capacity()), (1,257));
    odd.finish(|| false).unwrap();
    assert_eq!(odd.pending_capacity(), 0);
    let mut tiny = tiny::Decoder::default();
    tiny.feed(b"ab", || false, |_| panic!()).unwrap();
    assert_eq!(tiny.pending_capacity(), 3);
    tiny.feed(b"c\n", || false, |s| assert_eq!(s, "abc")).unwrap();
    assert_eq!(tiny.feed(b"abc\r\n", || false, |_| panic!()), Err(tiny::Stop::TooLong));
    let mut d = Decoder::default();
    let mut growths = 0;
    for i in 1..=stream::LIMIT {
        let previous = d.pending_capacity();
        d.feed(b"a", || false, |_| panic!()).unwrap();
        assert_eq!(d.pending_capacity(), i.next_power_of_two().max(64));
        growths += usize::from(previous != d.pending_capacity());
    }
    assert_eq!(growths, 11);
    assert_eq!(d.pending_len(), stream::LIMIT);
    assert_eq!(d.feed(b"a", || false, |_| panic!()), Err(Stop::TooLong));
    assert_eq!(d.pending_len(), 0);
    assert_eq!(d.finish(|| false), Err(Stop::TooLong));
    assert_eq!(d.pending_capacity(), 0);
    let mut d = Decoder::default();
    d.feed(&[b'a'; 97], || false, |_| panic!()).unwrap();
    assert_eq!(d.pending_capacity(), 97);
    d.feed(&[b'b'; 400], || false, |_| panic!()).unwrap();
    assert_eq!(d.pending_capacity(), 497);
    assert_eq!(d.feed(b"", || true, |_| panic!()), Err(Stop::Cancelled));
    assert_eq!(d.pending_capacity(), 0);

    for byte in 0..=255 {
        let mut d = Decoder::default();
        d.feed(&[byte], || false, |_| panic!()).unwrap();
        let result = d.feed(b"\n", || false, |_| panic!());
        if byte >= 128 {
            assert_eq!(result, Err(Stop::InvalidUtf8));
            assert_eq!(d.pending_capacity(), 0);
            assert_eq!(d.feed(input, || false, |_| panic!()), result);
        } else { result.unwrap(); }
    }
    let mut d = Decoder::default();
    d.feed(b"\xff", || false, |_| panic!()).unwrap();
    d.finish(|| false).unwrap();

    let mut d = Decoder::default();
    let sent = std::cell::Cell::new(false);
    assert_eq!(d.feed(input, || sent.get(), |s| {
        assert_eq!(s, "🌊é");
        sent.set(true);
    }), Err(Stop::Cancelled));
    assert!(sent.get());
    assert_eq!(d.feed(input, || false, |_| panic!()), Err(Stop::Cancelled));
    let mut polls = 0;
    let mut d = Decoder::default();
    assert_eq!(d.feed(&vec![0; 100_000], || {polls += 1; polls == 3}, |_| panic!()), Err(Stop::Cancelled));
    assert_eq!(d.pending_len(), 0);
    assert_eq!(Decoder::default().finish(|| true), Err(Stop::Cancelled));
    for finish in [true, false] {
        let mut d = Decoder::default();
        d.feed(b"data: partial", || false, |_| panic!()).unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if finish { d.finish(|| panic!("cancel probe")) }
            else { d.feed(b"\n", || false, |_| panic!("send")) }
        }));
        assert!(result.is_err());
        assert_eq!(d.feed(b"", || false, |_| panic!()), Err(Stop::Closed));
    }
    assert_eq!(Decoder::default().feed(b"", || true, |_| panic!()), Err(Stop::Cancelled));
}
"#,
    );
    let dir = std::env::temp_dir().join(format!("blazar-lines-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("main.rs"), code).unwrap();
    let status = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .current_dir(&dir)
        .args(["--edition=2024", "-Dwarnings", "-Funsafe-code", "main.rs"])
        .status()
        .unwrap();
    assert!(status.success());
    let run = Command::new(dir.join("main")).output().unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn text_stages_are_ordered_and_typed() {
    for source in [
        "lines f { split_lf; decode_lossy; }",
        "lines f { split_lf(0); decode_strict; }",
        "lines f { split_lf(1048577); decode_strict; }",
        "lines f { split_lf(5); decode_lossy; }",
        "lines std { split_lf(5); decode_strict; }",
        "lines f { decode_lossy; trim; }",
        "lines f { decode_lossy; split_lf; strip_prefix(3); }",
        "lines f { decode_lossy; split_lf; decode_lossy; }",
        "lines f { decode_lossy; split_lf; unknown; }",
        "lines f { decode_lossy; split_lf; } lines f { decode_lossy; split_lf; }",
        "lines String { decode_lossy; split_lf; }",
    ] {
        assert!(compile(source).is_err(), "{source}");
    }
    let collision = "snapshot Foo { x: bool } lines FooSnapshot { decode_lossy; split_lf; }";
    assert_eq!(compile(collision).unwrap_err().code, "E-TYPE");
    let rust =
        compile(r#"lines events { decode_lossy; split_lf; strip_prefix("event:\""); }"#).unwrap();
    assert!(rust.contains(r#"line.strip_prefix("event:\"")"#));
}
