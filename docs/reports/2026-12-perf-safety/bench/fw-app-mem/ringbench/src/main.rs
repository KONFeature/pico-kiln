use kiln_log::Ring;
use std::{hint::black_box, time::Instant};
fn main() {
    let mut r = Ring::<8192>::new();
    let line = b"2026-12-05T10:00:00Z INFO  ctrl  tick temp=1123.4 target=1200.0 ssr=75.5 rate=98.7\n";
    for _ in 0..200 { r.push(line); }
    let mut out = [0u8; 8192];
    let n = r.snapshot(&mut out);
    let it = 100_000u32; let t = Instant::now();
    for _ in 0..it { black_box(r.snapshot(black_box(&mut out))); }
    println!("Ring::snapshot 8 KiB ring: {} B out, {:.0} ns/op (host)", n, t.elapsed().as_nanos() as f64 / it as f64);
    let t = Instant::now();
    for _ in 0..it { for _ in 0..1 { r.push(black_box(line)); } }
    println!("Ring::push one 80 B line: {:.0} ns/op (host)", t.elapsed().as_nanos() as f64 / it as f64);
}
