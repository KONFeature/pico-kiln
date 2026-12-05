//! TEMPORARY robustness fuzz (AM lane): random + mutated-seed inputs into every
//! hand-rolled parser reachable from the network / flash. Debug build => overflow
//! checks ON, so arithmetic that would silently wrap in the release firmware is
//! reported too. Catches panics per target and prints the first failing input.
use kiln_app::{api, config, profile_json, recovery_io, timefmt};
use std::panic::{catch_unwind, AssertUnwindSafe};

struct Rng(u64);
impl Rng { fn next(&mut self) -> u64 { self.0 ^= self.0 << 13; self.0 ^= self.0 >> 7; self.0 ^= self.0 << 17; self.0 } fn below(&mut self, n: usize) -> usize { (self.next() % n as u64) as usize } }

fn mutate(r: &mut Rng, seed: &str) -> String {
    let mut b = seed.as_bytes().to_vec();
    for _ in 0..1 + r.below(6) {
        if b.is_empty() { b.push(b'{'); }
        let i = r.below(b.len());
        match r.below(6) {
            0 => b[i] = r.next() as u8,
            1 => { b.remove(i); }
            2 => b.insert(i, b"{}[]\",:-.eE0123456789\\ u"[r.below(24)]),
            3 => { let j = r.below(b.len()); b.truncate(j.max(1)); }
            4 => { let j = r.below(b.len()); let c = b[j..].to_vec(); b.extend_from_slice(&c); }
            _ => { let n = b"99999999999999999999999999999999999999999"; for (k, d) in n.iter().take(r.below(40)).enumerate() { b.insert((i + k).min(b.len()), *d); } }
        }
    }
    String::from_utf8_lossy(&b).into_owned()
}

fn run(name: &str, seeds: &[String], iters: usize, f: impl Fn(&str)) {
    let mut r = Rng(0x9E3779B97F4A7C15);
    let mut fails = 0;
    let mut first: Option<String> = None;
    for _ in 0..iters {
        let k = r.below(seeds.len()); let s = mutate(&mut r, &seeds[k]);
        if catch_unwind(AssertUnwindSafe(|| f(&s))).is_err() {
            fails += 1;
            if first.is_none() { first = Some(s.chars().take(160).collect()); }
        }
    }
    println!("{name:<28} {iters:>8} inputs  panics={fails}{}", first.map(|f| format!("  first: {f:?}")).unwrap_or_default());
}

fn main() {
    std::panic::set_hook(Box::new(|_| {}));
    let cfg = std::fs::read_to_string("config.example.json").unwrap();
    let prof = std::fs::read_to_string("../profiles/biscuit_faience.json").unwrap();
    let csv = "timestamp,elapsed_seconds,current_temp_c,target_temp_c,ssr_output_percent,state,step_name,step_index,total_steps,measured_rate_c_per_hour\n2026-12-05T10:00:00,3600.0,1123.46,1200.00,75.50,RUNNING,ramp,3,7,98.7\n2026-12-05T10:00:30,3630.0,1125.46,1200.00,75.50,RUNNING,ramp,3,7,98.7\n".to_string();
    let cmd = vec![r#"{"profile":"cone6.json","start_time":1790000000}"#.to_string(), r#"{"mode":"STANDARD","max_temp":300}"#.to_string()];
    let it = 300_000;
    run("api::json_get_str/f64", &cmd, it, |s| { let _ = api::json_get_str(s, "profile"); let _ = api::json_get_str(s, "mode"); let _ = api::json_get_f64(s, "start_time"); let _ = api::json_get_f64(s, "max_temp"); let _ = api::json_get_number(s, "x"); });
    run("config::parse", &[cfg.clone()], it, |s| { let _ = config::parse(s); });
    run("config::parse_over", &[cfg.clone(), "{\"MAX_TEMP\":1300}".into()], it, |s| { let _ = config::parse_over(config::KilnConfig::default(), s); });
    run("profile_json::parse_profile", &[prof.clone()], it, |s| { let _ = profile_json::parse_profile(s); });
    run("recovery_io::last_log_entry", &[csv.clone()], it, |s| { let _ = recovery_io::last_log_entry_from_csv(s); let _ = recovery_io::last_line_is_recovery_marker(s); });
    run("recovery_io::active_run", &["cone6_2026-12-05_10-00-00.csv\n2".into()], it, |s| { let _ = recovery_io::parse_active_run(s); let _ = recovery_io::profile_stem(s); let _ = recovery_io::is_recovery_candidate(s); });
    // timefmt::civil over the full i64 range (start_time from a POST body is `as i64`-cast and echoed via write_iso)
    let mut r = Rng(12345); let mut bad = 0; let mut first = 0i64;
    for k in 0..2_000_000u64 { let v = match k % 4 { 0 => r.next() as i64, 1 => i64::MAX - (r.next() % 1000) as i64, 2 => i64::MIN + (r.next() % 1000) as i64, _ => (r.next() % 100_000_000_000_000) as i64 };
        if catch_unwind(|| { let mut s = String::new(); let _ = timefmt::write_iso(&mut s, v); }).is_err() { bad += 1; if bad == 1 { first = v; } } }
    println!("{:<28} {:>8} inputs  panics={bad}{}", "timefmt::write_iso(i64)", 2_000_000, if bad > 0 { format!("  first: {first}") } else { String::new() });
}
