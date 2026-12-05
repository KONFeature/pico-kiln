//! TEMPORARY host bench for the AM lane: byte sizes + ns/op of the Core-0 builders.
use core::fmt::{self, Write};
use kiln_app::{config::KilnConfig, csv, json};
use kiln_core::profile::StepKind;
use kiln_core::protocol::{ProfileName, ScheduledSnapshot, Status, TuningSnapshot};
use kiln_core::state::{KilnError, KilnState};
use kiln_core::tuner::{TuningMode, TuningStage};
use std::hint::black_box;
use std::time::Instant;

/// Fixed-capacity sink, like heapless::String<N> (no alloc in the loop).
struct Buf<const N: usize> { b: [u8; N], n: usize }
impl<const N: usize> Buf<N> { fn new() -> Self { Self { b: [0; N], n: 0 } } fn clear(&mut self) { self.n = 0 } }
impl<const N: usize> Write for Buf<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let by = s.as_bytes();
        if self.n + by.len() > N { return Err(fmt::Error); }
        self.b[self.n..self.n + by.len()].copy_from_slice(by);
        self.n += by.len();
        Ok(())
    }
}

fn running() -> Status {
    Status {
        timestamp: 1_790_000_000, state: KilnState::Running, current_temp: 1123.46, target_temp: 1200.0,
        ssr_output: 75.5, elapsed: 36065.2, error: None, step_index: Some(3), step_kind: Some(StepKind::Ramp),
        total_steps: Some(7), desired_rate: 100.0, step_elapsed: 1234.5, is_recovering: false,
        recovery_target_temp: None, stall_advances: 0, measured_rate: 98.7,
        profile_name: Some(ProfileName::new("cone6_glaze_slow_cool.json").unwrap()),
        scheduled: Some(ScheduledSnapshot { profile: ProfileName::new("bisque.json").unwrap(), start_time: 1_790_100_000, seconds_until_start: 3600 }),
        tuning: None,
    }
}

fn bench<F: FnMut()>(name: &str, bytes: usize, mut f: F) {
    for _ in 0..20_000 { f(); }
    let iters = 400_000u32;
    let t = Instant::now();
    for _ in 0..iters { f(); }
    let ns = t.elapsed().as_nanos() as f64 / iters as f64;
    println!("{name:<34} {bytes:>5} B  {ns:>8.1} ns/op (host)");
}

fn main() {
    let idle = Status::idle();
    let run = running();
    let mut err = run; err.state = KilnState::Error; err.error = Some(KilnError::MaxTempExceeded { temp: 1350.5, max: 1300.0 });
    let mut tun = run; tun.state = KilnState::Tuning;
    tun.tuning = Some(TuningSnapshot { stage: TuningStage::Running, mode: TuningMode::Standard, max_temp: 500.0, step_index: 2, total_steps: 6,
        step_elapsed: 321.0, ssr_percent: 50.0, target_temp: Some(300.0), timeout: 3600.0, plateau_detected: false, peak_temp: 310.2 });
    println!("size_of::<Status>() = {} B", core::mem::size_of::<Status>());
    let cfg = KilnConfig::default();
    for (n, s) in [("status idle", &idle), ("status running", &run), ("status error", &err), ("status tuning", &tun)] {
        let mut b = Buf::<2048>::new();
        json::write_status_json(&mut b, s).unwrap();
        let len = b.n;
        bench(&format!("write_status_json {n}"), len, || { b.clear(); json::write_status_json(&mut b, black_box(s)).unwrap(); black_box(&b.b); });
    }
    {
        let mut b = Buf::<2048>::new();
        json::write_scheduled_endpoint(&mut b, &run).unwrap(); let len = b.n;
        bench("write_scheduled_endpoint", len, || { b.clear(); json::write_scheduled_endpoint(&mut b, black_box(&run)).unwrap(); black_box(&b.b); });
    }
    {
        let mut b = Buf::<2048>::new();
        cfg.write_json(&mut b).unwrap(); let len = b.n;
        println!("config JSON (default) = {len} B");
        bench("KilnConfig::write_json", len, || { b.clear(); black_box(&cfg).write_json(&mut b).unwrap(); black_box(&b.b); });
        let text = core::str::from_utf8(&b.b[..b.n]).unwrap().to_string();
        bench("config::parse (full body)", len, || { black_box(kiln_app::config::parse(black_box(&text)).unwrap()); });
    }
    {
        let mut b = Buf::<256>::new();
        csv::write_row(&mut b, &run).unwrap(); let len = b.n;
        bench("csv::write_row running", len, || { b.clear(); csv::write_row(&mut b, black_box(&run)).unwrap(); black_box(&b.b); });
        println!("csv header = {} B", csv::HEADER.len());
    }
    // Status copy (Watch::try_get clones the struct)
    bench("Status copy (try_get clone)", core::mem::size_of::<Status>(), || { let s = black_box(run); black_box(s); });
}
