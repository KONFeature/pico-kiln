//! Host model of kiln-firmware's littlefs usage: SAME littlefs2 0.8.1 / geometry
//! (4 KiB block x 384, 256 B read/prog/cache, lookahead 4 words, block_cycles 500)
//! over an instrumented RAM device. Counts reads/progs/erases per operation.
use littlefs2::driver::Storage;
use littlefs2::fs::{Allocation, Filesystem};
use littlefs2::io::{Error, Result, SeekFrom};
use littlefs2::path;
use littlefs2::path::PathBuf;
use std::cell::RefCell;

const BS: usize = 4096;
const BC: usize = 384;

#[derive(Default, Clone, Copy)]
struct Cnt { reads: u64, read_bytes: u64, progs: u64, prog_bytes: u64, erases: u64 }
thread_local! {
    static CNT: RefCell<Cnt> = RefCell::new(Cnt::default());
    static WEAR: RefCell<Vec<u32>> = RefCell::new(vec![0; BC]);
}
fn cnt() -> Cnt { CNT.with(|c| *c.borrow()) }
fn delta(a: Cnt, b: Cnt) -> Cnt { Cnt { reads: b.reads - a.reads, read_bytes: b.read_bytes - a.read_bytes, progs: b.progs - a.progs, prog_bytes: b.prog_bytes - a.prog_bytes, erases: b.erases - a.erases } }

struct Ram { d: Vec<u8> }
impl Storage for Ram {
    type CACHE_SIZE = littlefs2::consts::U256;
    type LOOKAHEAD_SIZE = littlefs2::consts::U4;
    const READ_SIZE: usize = 256;
    const WRITE_SIZE: usize = 256;
    const BLOCK_SIZE: usize = BS;
    const BLOCK_COUNT: usize = BC;
    const BLOCK_CYCLES: isize = 500;
    fn read(&mut self, off: usize, buf: &mut [u8]) -> Result<usize> {
        CNT.with(|c| { let mut c = c.borrow_mut(); c.reads += 1; c.read_bytes += buf.len() as u64; });
        buf.copy_from_slice(&self.d[off..off + buf.len()]); Ok(buf.len())
    }
    fn write(&mut self, off: usize, data: &[u8]) -> Result<usize> {
        if off % 256 != 0 || data.len() % 256 != 0 { return Err(Error::IO); }
        CNT.with(|c| { let mut c = c.borrow_mut(); c.progs += 1; c.prog_bytes += data.len() as u64; });
        self.d[off..off + data.len()].copy_from_slice(data); Ok(data.len())
    }
    fn erase(&mut self, off: usize, len: usize) -> Result<usize> {
        CNT.with(|c| c.borrow_mut().erases += 1);
        WEAR.with(|w| w.borrow_mut()[off / BS] += 1);
        for b in &mut self.d[off..off + len] { *b = 0xff; } Ok(len)
    }
}

fn p(s: &str) -> PathBuf { PathBuf::try_from(s).unwrap() }

// Model timings (datasheet-based, NOT measured on device): W25Q32 sector erase typ 45 ms / max 400 ms,
// page program typ 0.4 ms / max 3 ms; XIP read ~20 MB/s effective + littlefs CRC.
fn est_ms(d: Cnt) -> (f64, f64) {
    let typ = d.erases as f64 * 45.0 + d.progs as f64 * 0.4 + d.read_bytes as f64 / 20_000.0;
    let max = d.erases as f64 * 400.0 + d.progs as f64 * 3.0 + d.read_bytes as f64 / 20_000.0;
    (typ, max)
}
fn show(name: &str, d: Cnt) {
    let (t, m) = est_ms(d);
    println!("{name:<44} erases={:>3} progs={:>3} ({:>5} B) reads={:>4} ({:>6} B)  stall~{:>6.1} ms typ / {:>6.0} ms worst", d.erases, d.progs, d.prog_bytes, d.reads, d.read_bytes, t, m);
}

fn with_fs<R>(dev: &mut Ram, f: impl FnOnce(&Filesystem<'_, Ram>) -> Result<R>) -> R {
    Filesystem::mount_and_then(dev, f).unwrap()
}
fn append(dev: &mut Ram, dir: &str, name: &str, bytes: &[u8], create: bool) {
    with_fs(dev, |fs| {
        fs.open_file_with_options_and_then(
            |o| if create { o.write(true).create(true).truncate(true) } else { o.write(true).create(true).append(true) },
            &p(&format!("{dir}/{name}")),
            |f| { f.write(bytes)?; f.sync() })?; Ok(())
    })
}
fn wear_summary(label: &str, before: &[u32]) {
    let w: Vec<u32> = WEAR.with(|w| w.borrow().iter().zip(before).map(|(a, b)| a - b).collect());
    let tot: u32 = w.iter().sum(); let max = *w.iter().max().unwrap(); let used = w.iter().filter(|&&x| x > 0).count();
    println!("  [{label}] total erases={tot}, blocks touched={used}/{BC}, max erases on one block={max}");
}
fn wear_snap() -> Vec<u32> { WEAR.with(|w| w.borrow().clone()) }

fn main() {
    let mut dev = Ram { d: vec![0xff; BS * BC] };
    Filesystem::format(&mut dev).unwrap();
    with_fs(&mut dev, |fs| { fs.create_dir(path!("profiles"))?; fs.create_dir(path!("logs"))?; fs.create_dir(path!("diag")) });
    // realistic population: 6 profiles (1 KB), 10 old CSV logs (~100 KB), 8 diag files (~20KB), config
    let kb = |n: usize| vec![b'x'; n];
    for i in 0..6 { append(&mut dev, "profiles", &format!("prof{i}.json"), &kb(900), true); }
    for i in 0..6 { append(&mut dev, "logs", &format!("run_2026-01-{:02}_10-00-00.csv", i + 1), &kb(100_000), true); }
    for i in 0..4 { append(&mut dev, "diag", &format!("diag-{:06}.log", i), &kb(20_000), true); }
    with_fs(&mut dev, |fs| fs.open_file_with_options_and_then(|o| o.write(true).create(true), path!("config.json"), |f| { f.write(&kb(1000))?; f.sync() })).clone();

    println!("== 1. Cost of one mount + trivial read-only ops (populated FS: 6 profiles, 6 logs, 4 diag) ==");
    let a = cnt(); with_fs(&mut dev, |_| Ok(())); show("mount+unmount only", delta(a, cnt()));
    let a = cnt(); with_fs(&mut dev, |fs| fs.metadata(&p("logs/run_2026-01-05_10-00-00.csv")).map(|_| ())); show("size() (mount+stat)", delta(a, cnt()));
    let a = cnt(); with_fs(&mut dev, |fs| { let mut b = [0u8; 1024]; fs.open_file_and_then(&p("logs/run_2026-01-05_10-00-00.csv"), |f| { f.seek(SeekFrom::Start(50_000))?; f.read(&mut b) }).map(|_| ()) }); show("read_chunk(1 KiB @50 KB) mount+open+seek+read", delta(a, cnt()));
    let a = cnt(); with_fs(&mut dev, |fs| { let mut b = [0u8; 1024]; fs.open_file_and_then(&p("logs/run_2026-01-05_10-00-00.csv"), |f| f.read(&mut b)).map(|_| ()) }); show("read_chunk(1 KiB @0)", delta(a, cnt()));
    let a = cnt(); with_fs(&mut dev, |fs| fs.available_space().map(|_| ())); show("available_bytes() (lfs_fs_size traverse)", delta(a, cnt()));
    let a = cnt(); with_fs(&mut dev, |fs| fs.read_dir_and_then(path!("logs"), |rd| { for e in rd { e?; } Ok(()) })); show("for_each(logs) 6 entries", delta(a, cnt()));
    // download of the 100 KB log by 1 KiB chunks
    let a = cnt(); let mut off = 0u32; while off < 100_000 { let mut b = [0u8; 1024]; let n = with_fs(&mut dev, |fs| fs.open_file_and_then(&p("logs/run_2026-01-05_10-00-00.csv"), |f| { if off > 0 { f.seek(SeekFrom::Start(off))?; } f.read(&mut b) })); if n == 0 { break; } off += n as u32; }
    show("download 100 KB log as 98 x 1 KiB chunks", delta(a, cnt()));

    println!("\n== 2. CSV flush pattern during a firing (header, then periodic append of rows + diag lines, ONE mount) ==");
    let row = b"2026-12-05T10:00:00,3600.0,1123.46,1200.00,75.50,RUNNING,ramp,3,7,98.7\n"; // 72 B (measured)
    for &(label, interval_s, rows_per_flush) in &[("120 s flush (today), 4 rows/flush", 120u32, 4usize), ("30 s flush (1 row per logging tick)", 30, 1), ("10 s flush", 10, 1)] {
        let mut d2 = Ram { d: dev.d.clone() };
        let wb = wear_snap();
        append(&mut d2, "logs", "fire.csv", b"timestamp,elapsed_seconds,current_temp_c,target_temp_c,ssr_output_percent,state,step_name,step_index,total_steps,measured_rate_c_per_hour\n", true);
        let hours = 12u32; let flushes = hours * 3600 / interval_s;
        let a = cnt();
        let diag_line = vec![b'd'; 100];
        for i in 0..flushes {
            let mut rows = Vec::new(); for _ in 0..rows_per_flush { rows.extend_from_slice(row); }
            let diag: Vec<u8> = (0..(10 * interval_s / 120).max(1)).flat_map(|_| diag_line.clone()).collect();
            let one = cnt();
            with_fs(&mut d2, |fs| {
                fs.open_file_with_options_and_then(|o| o.write(true).create(true).append(true), &p("logs/fire.csv"), |f| { f.write(&rows)?; f.sync() })?;
                fs.open_file_with_options_and_then(|o| o.write(true).create(true).append(true), &p("diag/diag-000008.log"), |f| { f.write(&diag)?; f.sync() })?; Ok(()) });
            if i == 10 { show(&format!("  one steady flush ({label})"), delta(one, cnt())); }
        }
        let tot = delta(a, cnt());
        println!("{label}: 12 h firing = {flushes} flushes: erases={} progs={} ({} B)", tot.erases, tot.progs, tot.prog_bytes);
        wear_summary(label, &wb);
    }

    println!("\n== 3. Upload to flash: 8 KiB accumulator flushes to upload.tmp then rename (profile 2 KB / 100 KB / 500 KB) ==");
    for &sz in &[2_000usize, 100_000, 500_000] {
        let mut d2 = Ram { d: dev.d.clone() }; // note: 500 KB needs free space; delete logs first
        with_fs(&mut d2, |fs| { for i in 0..6 { fs.remove(&p(&format!("logs/run_2026-01-{:02}_10-00-00.csv", i + 1)))?; } Ok(()) });
        let a = cnt(); let mut worst = Cnt::default(); let mut sent = 0;
        append(&mut d2, "", "upload.tmp", b"", true);
        while sent < sz { let n = (8192).min(sz - sent); let one = cnt(); append(&mut d2, "", "upload.tmp", &kb(n), false); let dd = delta(one, cnt()); if dd.erases > worst.erases { worst = dd; } sent += n; }
        let one = cnt(); with_fs(&mut d2, |fs| fs.rename(path!("upload.tmp"), &p("profiles/new.json"))); let ren = delta(one, cnt());
        show(&format!("upload {sz} B total (8 KiB flushes)"), delta(a, cnt()));
        show("   worst single 8 KiB flush window", worst);
        show("   final rename window", ren);
    }

    println!("\n== 4. active_run pointer / config write (tmp + rename) ==");
    let a = cnt();
    with_fs(&mut dev, |fs| { fs.open_file_with_options_and_then(|o| o.write(true).create(true).truncate(true), path!("active_run.tmp"), |f| { f.write(b"cone6_2026-12-05_10-00-00.csv")?; f.sync() })?; fs.rename(path!("active_run.tmp"), path!("active_run")) });
    show("write_active_run", delta(a, cnt()));
    let a = cnt();
    with_fs(&mut dev, |fs| { fs.open_file_with_options_and_then(|o| o.write(true).create(true).truncate(true), path!("config.tmp"), |f| { f.write(&kb(1000))?; f.sync() })?; fs.rename(path!("config.tmp"), path!("config.json")) });
    show("write_config (1000 B)", delta(a, cnt()));
    let a = cnt(); with_fs(&mut dev, |fs| fs.remove(path!("active_run"))); show("clear_active_run", delta(a, cnt()));

    println!("\n== 5. prune: remove_batch of 3 oldest 100 KB logs (one window) ==");
    let a = cnt(); with_fs(&mut dev, |fs| { for i in 0..3 { fs.remove(&p(&format!("logs/run_2026-01-{:02}_10-00-00.csv", i + 1)))?; } Ok(()) }); show("remove 3 x 100 KB files", delta(a, cnt()));
}
