//! Tier 2 (RFC §5.2 #4): Exhaustive tests for the interpreter-only deterministic
//! concurrency scheduler (`--det-sched`, PCT/random/rr, virtual clock, instant
//! deadlock detection `E-SCHED-DEADLOCK`, and `bs1_` schedule replay).

use std::path::PathBuf;
use std::process::Command;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use blazar::json;
use blazar::sched::{
    SchedPolicy, VIRTUAL_UNIX_EPOCH_MS, decode_sched_replay_token, encode_sched_replay_token,
};

fn blazar_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_blazar"))
}

fn tmp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "blazar-tier2-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn bs1_schedule_replay_codec_roundtrip_and_validation() {
    for policy in [SchedPolicy::Pct, SchedPolicy::Random, SchedPolicy::RoundRobin] {
        for tape in [&[][..], &[0u8, 1, 42, 255][..]] {
            let tok = encode_sched_replay_token(policy, 0xDEAD_BEEF_CAFE_0001, 17, tape);
            assert!(tok.starts_with("bs1_"));
            let dec = decode_sched_replay_token(&tok).expect("decode bs1_");
            assert_eq!(dec.policy, policy);
            assert_eq!(dec.seed, 0xDEAD_BEEF_CAFE_0001);
            assert_eq!(dec.case_idx, 17);
            assert_eq!(dec.tape_bytes, tape);
        }
    }
    assert!(decode_sched_replay_token("bt1_00").is_err());
    assert!(decode_sched_replay_token("bs1_abc").is_err());
    assert!(decode_sched_replay_token("bs1_0100").is_err());
    // Invalid version byte (2)
    let mut bad = encode_sched_replay_token(SchedPolicy::Pct, 1, 0, &[]);
    bad.replace_range(4..6, "02");
    assert!(decode_sched_replay_token(&bad).is_err());
    // Invalid policy byte (9)
    let mut bad_p = encode_sched_replay_token(SchedPolicy::Pct, 1, 0, &[]);
    bad_p.replace_range(6..8, "09");
    assert!(decode_sched_replay_token(&bad_p).is_err());
    // Policy string parsing
    assert_eq!(SchedPolicy::parse("pct").unwrap(), SchedPolicy::Pct);
    assert_eq!(SchedPolicy::parse("random").unwrap(), SchedPolicy::Random);
    assert_eq!(SchedPolicy::parse("rr").unwrap(), SchedPolicy::RoundRobin);
    assert!(SchedPolicy::parse("bogus").is_err());
}

#[test]
fn pct_catches_toctou_atomic_race_and_bs1_replays_identically() {
    let dir = tmp_dir("toctou");
    let blz = dir.join("race.blz");
    std::fs::write(
        &blz,
        r#"
test "lost update TOCTOU race" {
    let ctr: AtomicU64 = AtomicU64::new(0);
    let wg: WaitGroup = WaitGroup::new();
    wg.add(2);
    scope {
        spawn {
            let v: u64 = ctr.load();
            ctr.store(v + 1);
            wg.done();
        }
        spawn {
            let v: u64 = ctr.load();
            ctr.store(v + 1);
            wg.done();
        }
    }
    wg.wait();
    assert_eq(ctr.load(), 2);
}
"#,
    )
    .unwrap();

    let out = Command::new(blazar_bin())
        .args([
            "test", "--fast", "--det-sched", "--sched-policy", "pct",
            "--seed", "42", "--cases", "24", "--json",
        ])
        .arg(&blz)
        .output()
        .unwrap();
    assert!(!out.status.success(), "PCT must catch lost-update TOCTOU race");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let v = json::parse(&stdout).expect("valid test JSON");
    let failed = v.get("failed").and_then(|x| x.as_i64()).unwrap_or(0);
    assert_eq!(failed, 1, "expected 1 failed verdict, got json={stdout}");
    let tokens = v.get("replay_tokens").and_then(|x| x.as_array()).unwrap();
    assert_eq!(tokens.len(), 1);
    let tok = tokens[0].as_str().unwrap().to_string();
    assert!(tok.starts_with("bs1_"), "expected bs1_ token, got {tok}");
    let trace0 = v.get("tests").unwrap().as_array().unwrap()[0]
        .get("schedule_trace")
        .and_then(|x| x.as_array())
        .expect("expected schedule_trace on failure");
    assert!(!trace0.is_empty());

    // Replaying the exact bs1_ token 3 times must fail identically every time with the exact same trace.
    for _ in 0..3 {
        let rep = Command::new(blazar_bin())
            .args(["test", "--fast", "--replay", &tok, "--json"])
            .arg(&blz)
            .output()
            .unwrap();
        assert!(!rep.status.success(), "replay {tok} must reproduce failure");
        let rv = json::parse(&String::from_utf8_lossy(&rep.stdout)).unwrap();
        let trace_r = rv.get("tests").unwrap().as_array().unwrap()[0]
            .get("schedule_trace")
            .and_then(|x| x.as_array())
            .unwrap();
        assert_eq!(trace_r, trace0, "replay trace must match original bit-for-bit");
    }
}

#[test]
fn instant_deterministic_deadlock_detection_on_channels_and_waitgroup() {
    let dir = tmp_dir("deadlock");
    let blz = dir.join("deadlock.blz");
    std::fs::write(
        &blz,
        r#"
test "channel cycle deadlock" {
    let c1: Chan<u64> = Chan::new(1);
    let c2: Chan<u64> = Chan::new(1);
    scope {
        spawn {
            let _a = c1.recv();
            c2.send(1);
        }
        spawn {
            let _b = c2.recv();
            c1.send(2);
        }
    }
}

test "waitgroup missing done deadlock" {
    let wg: WaitGroup = WaitGroup::new();
    wg.add(1);
    wg.wait();
}
"#,
    )
    .unwrap();

    let t0 = Instant::now();
    let out = Command::new(blazar_bin())
        .args(["test", "--fast", "--det-sched", "--timeout-ms", "10000", "--json"])
        .arg(&blz)
        .output()
        .unwrap();
    let elapsed = t0.elapsed();
    assert!(
        elapsed.as_secs() < 5,
        "deadlock detection must be instant (not wait for 10s timeout), took {elapsed:?}"
    );
    assert!(!out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let v = json::parse(&stdout).expect("valid JSON");
    assert_eq!(v.get("failed").and_then(|x| x.as_i64()), Some(2));
    assert_eq!(v.get("timeout").and_then(|x| x.as_i64()), Some(0));
    let tests = v.get("tests").unwrap().as_array().unwrap();
    let err0 = tests[0].get("error").and_then(|x| x.as_str()).unwrap();
    let err1 = tests[1].get("error").and_then(|x| x.as_str()).unwrap();
    assert!(err0.contains("E-SCHED-DEADLOCK"), "expected E-SCHED-DEADLOCK, got: {err0}");
    assert!(err0.contains("chan#"), "expected chan# resource id in deadlock error: {err0}");
    assert!(err1.contains("E-SCHED-DEADLOCK"), "expected E-SCHED-DEADLOCK, got: {err1}");
    assert!(err1.contains("wg#"), "expected wg# resource id in deadlock error: {err1}");
}

#[test]
fn virtual_clock_advances_instantly_for_sleep_and_select_timeout() {
    let dir = tmp_dir("vclock");
    let blz = dir.join("vclock.blz");
    std::fs::write(
        &blz,
        format!(
            r#"
use std::time;

test "60 second virtual sleep and select timeout finishes instantly" {{
    let ch: Chan<u64> = Chan::new(1);
    let mut fired_timeout: bool = false;
    scope {{
        spawn {{
            time::sleep_ms(25000);
            ch.send(77);
        }}
        select {{
            recv(ch) as _v => {{
                assert(false);
            }}
            timeout(10000) => {{
                fired_timeout = true;
                assert_eq(time::monotonic_ms(), 10000);
            }}
        }}
        assert(fired_timeout);
        let got: Option<u64> = ch.recv();
        assert_eq(got.unwrap_or(0), 77);
        assert_eq(time::monotonic_ms(), 25000);
        time::sleep_ms(35000);
        assert_eq(time::monotonic_ms(), 60000);
        assert_eq(time::now_unix_ms(), {epoch} + 60000);
    }}
}}
"#,
            epoch = VIRTUAL_UNIX_EPOCH_MS
        ),
    )
    .unwrap();

    let t0 = Instant::now();
    let out = Command::new(blazar_bin())
        .args(["test", "--fast", "--det-sched", "--cases", "8"])
        .arg(&blz)
        .output()
        .unwrap();
    let elapsed = t0.elapsed();
    assert!(
        out.status.success(),
        "virtual clock test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(elapsed.as_secs() < 5, "60s virtual sleep took {elapsed:?}");
}

#[test]
fn nested_scopes_backpressure_select_fairness_and_quantum_yield() {
    let dir = tmp_dir("nested-fair");
    let blz = dir.join("nested.blz");
    std::fs::write(
        &blz,
        r#"
test "nested scopes and bounded channel backpressure" {
    let out_ch: Chan<u64> = Chan::new(1);
    scope {
        spawn {
            scope {
                spawn { out_ch.send(10); }
                spawn { out_ch.send(20); }
            }
            out_ch.send(30);
        }
        let a: u64 = out_ch.recv().unwrap_or(0);
        let b: u64 = out_ch.recv().unwrap_or(0);
        let c: u64 = out_ch.recv().unwrap_or(0);
        assert_eq(a + b + c, 60);
    }
}

test "loop quantum preempts compute spin loop" {
    let done: AtomicU64 = AtomicU64::new(0);
    scope {
        spawn {
            let mut spins: u64 = 0;
            while done.load() == 0 {
                let mut k: u64 = 0;
                while k < 100 { k = k + 1; }
                spins = spins + 1;
            }
            assert(spins >= 0);
        }
        spawn {
            let mut j: u64 = 0;
            while j < 80 { j = j + 1; }
            done.store(1);
        }
    }
    assert_eq(done.load(), 1);
}
"#,
    )
    .unwrap();

    for policy in ["pct", "random", "rr"] {
        let out = Command::new(blazar_bin())
            .args([
                "test", "--fast", "--det-sched", "--sched-policy", policy,
                "--seed", "99", "--cases", "12",
            ])
            .arg(&blz)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "policy={policy} failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn select_arm_choice_is_seeded_deterministic_and_fair() {
    let dir = tmp_dir("select-fair");
    let blz = dir.join("sel.blz");
    std::fs::write(
        &blz,
        r#"
pub fn main() {
    let c1: Chan<u64> = Chan::new(8);
    let c2: Chan<u64> = Chan::new(8);
    let mut i: u64 = 0;
    while i < 8 { c1.send(1); c2.send(2); i = i + 1; }
    let mut s: u64 = 0;
    let mut j: u64 = 0;
    while j < 8 {
        select {
            recv(c1) as _v => { s = s * 10 + 1; }
            recv(c2) as _v => { s = s * 10 + 2; }
        }
        j = j + 1;
    }
    println(s);
}
"#,
    )
    .unwrap();

    let run_seed = |seed: &str| {
        let out = Command::new(blazar_bin())
            .args(["run", "--fast", "--det-sched", "--seed", seed])
            .arg(&blz)
            .output()
            .unwrap();
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };

    let a1 = run_seed("12345");
    let a2 = run_seed("12345");
    assert_eq!(a1, a2, "same seed must produce identical select sequence");
    let (mut saw1, mut saw2) = (false, false);
    for s in ["1", "2", "3", "4", "12345"] {
        let r = run_seed(s);
        if r.contains('1') { saw1 = true; }
        if r.contains('2') { saw2 = true; }
    }
    assert!(saw1 && saw2, "select must pick both ready arms fairly");
}

#[test]
fn combined_tape_and_det_sched_single_bs1_replay_and_cli_guards() {
    let dir = tmp_dir("tape-sched");
    let blz = dir.join("combo.blz");
    std::fs::write(
        &blz,
        r#"
use std::testing;

test "tape plus concurrency race" {
    let t: u64 = testing::tape_range(0, 100);
    let ctr: AtomicU64 = AtomicU64::new(0);
    scope {
        spawn { let v: u64 = ctr.load(); ctr.store(v + 1); }
        spawn { let v: u64 = ctr.load(); ctr.store(v + 1); }
    }
    if t >= 30 { assert_eq(ctr.load(), 2); }
}
"#,
    )
    .unwrap();

    let out = Command::new(blazar_bin())
        .args(["test", "--fast", "--det-sched", "--seed", "7", "--cases", "40", "--json"])
        .arg(&blz)
        .output()
        .unwrap();
    assert!(!out.status.success(), "combo test must fail on race with t >= 30");
    let v = json::parse(&String::from_utf8_lossy(&out.stdout)).unwrap();
    let tok = v.get("replay_tokens").unwrap().as_array().unwrap()[0].as_str().unwrap().to_string();
    let dec = decode_sched_replay_token(&tok).unwrap();
    assert!(!dec.tape_bytes.is_empty(), "bs1_ token should embed shrunk tape bytes");

    let rep = Command::new(blazar_bin())
        .args(["test", "--fast", "--replay", &tok, "--json"])
        .arg(&blz)
        .output()
        .unwrap();
    assert!(!rep.status.success(), "replaying combined bs1_ token must reproduce failure");

    let bad1 = Command::new(blazar_bin()).args(["test", "--compiled", "--det-sched"]).arg(&blz).output().unwrap();
    assert!(!bad1.status.success());
    assert!(String::from_utf8_lossy(&bad1.stderr).contains("--fast"));

    let bad2 = Command::new(blazar_bin()).args(["test", "--compiled", "--replay", &tok]).arg(&blz).output().unwrap();
    assert!(!bad2.status.success());
    assert!(String::from_utf8_lossy(&bad2.stderr).contains("--fast"));

    let emit_out = Command::new(blazar_bin()).arg("emit").arg(&blz).output().unwrap();
    assert!(emit_out.status.success());
    let emitted = String::from_utf8_lossy(&emit_out.stdout);
    assert!(!emitted.contains("DetScheduler"));
    assert!(!emitted.contains("E-SCHED-DEADLOCK"));
}

#[test]
fn blazar_run_det_sched_deadlock_emits_replay_command() {
    let dir = tmp_dir("run-deadlock");
    let blz = dir.join("main.blz");
    std::fs::write(&blz, "pub fn main() { let ch: Chan<u64> = Chan::new(1); let _x = ch.recv(); }\n").unwrap();

    let out = Command::new(blazar_bin())
        .args(["run", "--fast", "--det-sched", "--seed", "11"])
        .arg(&blz)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("E-SCHED-DEADLOCK"), "stderr={stderr}");
    assert!(stderr.contains("--replay-sched bs1_"), "stderr={stderr}");
    let tok = stderr.split("--replay-sched ").nth(1).unwrap().split_whitespace().next().unwrap();
    let rep = Command::new(blazar_bin())
        .args(["run", "--fast", "--replay-sched", tok])
        .arg(&blz)
        .output()
        .unwrap();
    assert!(!rep.status.success());
    assert!(String::from_utf8_lossy(&rep.stderr).contains("E-SCHED-DEADLOCK"));
}

fn run_cmd_bounded(cmd: &mut Command, timeout_secs: u64) -> std::process::Output {
    use std::process::Stdio;
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn blazar subprocess");
    let deadline = Instant::now() + std::time::Duration::from_secs(timeout_secs);
    loop {
        if child.try_wait().expect("try_wait").is_some() {
            return child.wait_with_output().expect("wait_with_output");
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let out = child.wait_with_output().expect("wait after kill");
            panic!(
                "subprocess exceeded {timeout_secs}s watchdog!\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn review_h1_three_task_pct_starvation_counterexample_completes() {
    // Astra H1 exact counterexample: seed=1, case=0, 2 spinning children + parent releaser.
    let dir = tmp_dir("h1-3task");
    let blz = dir.join("starve3.blz");
    std::fs::write(
        &blz,
        r#"
test "3-task PCT starvation regression" {
    let release: AtomicU64 = AtomicU64::new(0);
    let done: AtomicU64 = AtomicU64::new(0);
    scope {
        spawn {
            while release.load() == 0 {
                let mut k: u64 = 0;
                while k < 40 { k = k + 1; }
            }
            done.add(1);
        }
        spawn {
            while release.load() == 0 {
                let mut k: u64 = 0;
                while k < 40 { k = k + 1; }
            }
            done.add(1);
        }
        // Parent must still get scheduled to flip `release`!
        let mut w: u64 = 0;
        while w < 50 { w = w + 1; }
        release.store(1);
    }
    assert_eq(done.load(), 2);
}
"#,
    )
    .unwrap();

    for seed in ["1", "2", "42"] {
        let mut cmd = Command::new(blazar_bin());
        cmd.args([
            "test", "--fast", "--det-sched", "--sched-policy", "pct",
            "--seed", seed, "--cases", "10", "--timeout-ms", "5000",
        ])
        .arg(&blz);
        let out = run_cmd_bounded(&mut cmd, 8);
        assert!(
            out.status.success(),
            "H1 3-task starvation failed for seed={seed}:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn review_h2_spinner_plus_sleeper_advances_virtual_clock() {
    let dir = tmp_dir("h2-spin-sleep");
    let blz = dir.join("spin_sleep.blz");
    std::fs::write(
        &blz,
        r#"
use std::time;

test "spinner plus timer sleeper makes deterministic progress" {
    let ready: AtomicU64 = AtomicU64::new(0);
    scope {
        spawn {
            time::sleep_ms(500);
            ready.store(1);
        }
        while ready.load() == 0 {
            let mut k: u64 = 0;
            while k < 40 { k = k + 1; }
        }
    }
    assert(time::monotonic_ms() >= 500);
}
"#,
    )
    .unwrap();

    let mut cmd = Command::new(blazar_bin());
    cmd.args(["test", "--fast", "--det-sched", "--seed", "5", "--cases", "8", "--timeout-ms", "5000"])
        .arg(&blz);
    let out = run_cmd_bounded(&mut cmd, 8);
    assert!(
        out.status.success(),
        "H2 spinner+sleeper failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn review_h3_spawned_worker_inherits_active_tape_and_shrinks_bs1() {
    let dir = tmp_dir("h3-worker-tape");
    let blz = dir.join("worker_tape.blz");
    std::fs::write(
        &blz,
        r#"
use std::testing;

test "spawned worker draws from shared Tape" {
    let out_ch: Chan<u64> = Chan::new(1);
    scope {
        spawn {
            let v: u64 = testing::tape_range(0, 200);
            out_ch.send(v);
        }
    }
    let got: u64 = out_ch.recv().unwrap_or(0);
    assert(got < 100);
}
"#,
    )
    .unwrap();

    let mut cmd = Command::new(blazar_bin());
    cmd.args(["test", "--fast", "--det-sched", "--seed", "19", "--cases", "32", "--json"])
        .arg(&blz);
    let out = run_cmd_bounded(&mut cmd, 8);
    assert!(!out.status.success(), "worker Tape draw >= 100 must fail");
    let v = json::parse(&String::from_utf8_lossy(&out.stdout)).unwrap();
    let tok = v.get("replay_tokens").unwrap().as_array().unwrap()[0].as_str().unwrap().to_string();
    let dec = decode_sched_replay_token(&tok).unwrap();
    assert!(!dec.tape_bytes.is_empty(), "H3: spawned worker Tape draw must be tracked & encoded in bs1_");

    let mut rep = Command::new(blazar_bin());
    rep.args(["test", "--fast", "--replay", &tok, "--json"]).arg(&blz);
    let r = run_cmd_bounded(&mut rep, 8);
    assert!(!r.status.success(), "replaying worker-tape bs1_ token must fail identically");
}

#[test]
fn review_m1_cli_args_forwarded_and_early_return_in_scope_clean() {
    let dir = tmp_dir("m1-cli-early");
    let blz = dir.join("cli_args.blz");
    std::fs::write(
        &blz,
        r#"
use std::cli;

fn early_ret_scope() -> u64 {
    let ch: Chan<u64> = Chan::new(1);
    scope {
        spawn { ch.send(99); }
        let v: u64 = ch.recv().unwrap_or(0);
        if v == 99 { return 42; }
    }
    return 0;
}

pub fn main() {
    let out_ch: Chan<String> = Chan::new(1);
    scope {
        spawn {
            let a: Vec<String> = cli::args();
            let mut first: String = a.get(0).unwrap_or(String::from("NONE"));
            let second: String = a.get(1).unwrap_or(String::from("NONE"));
            first.push_str(":");
            first.push_str(second);
            out_ch.send(first);
        }
    }
    let s: String = out_ch.recv().unwrap_or(String::from(""));
    let r: u64 = early_ret_scope();
    println(s);
    println(r);
}
"#,
    )
    .unwrap();

    let mut cmd = Command::new(blazar_bin());
    cmd.args(["run", "--fast", "--det-sched", "--seed", "3"])
        .arg(&blz)
        .args(["--", "alpha", "beta"]);
    let out = run_cmd_bounded(&mut cmd, 8);
    assert!(
        out.status.success(),
        "M1 CLI args / early return failed:\nstderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout_s = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = stdout_s.lines().collect();
    assert_eq!(lines, vec!["\"alpha:beta\"", "42"]);
}
