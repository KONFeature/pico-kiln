//! A fixed-capacity byte ring of newline-delimited records — the live-tail
//! snapshot buffer. Whole records are pushed; on overflow the oldest bytes are
//! dropped. `snapshot` returns a clean, line-aligned, valid-UTF-8 view.
//!
//! Every byte also gets a monotonic sequence number (the count of bytes ever
//! pushed), so a poller can ask for only what is new: `window_since` picks the
//! whole lines after a sequence the client already holds and `copy_window` reads
//! them out. Sequences are `u64` and never wrap within a device's life. The
//! firmware starts each boot's sequence at a random offset ([`Ring::offset_seq`]),
//! so a `since` held from the previous boot almost never falls inside the new
//! boot's `[oldest, total]` and gets a reset instead of a mixed-boot append. A ring
//! that is never offset (host tests, `kiln-sim`) starts at 0.

/// Fixed-capacity byte ring. `N` is the buffer size in bytes.
pub struct Ring<const N: usize> {
    buf: [u8; N],
    /// Index of the oldest byte.
    start: usize,
    /// Number of valid bytes currently stored (<= N).
    len: usize,
    /// True once any byte has been overwritten (the buffer has wrapped). Distinct
    /// from `len == N`: a buffer filled exactly to capacity without overflow is
    /// NOT wrapped, and all its bytes are whole records.
    wrapped: bool,
    /// Bytes ever pushed — the sequence number of the NEXT byte. Never reset, so
    /// `total - len` is the sequence of the oldest byte still held.
    total: u64,
}

/// A line-aligned slice of the ring, addressed by sequence number: `[from, to)`.
/// Planned under one short lock by [`Ring::window_since`] (so the response
/// headers can carry `to` before any body byte is produced) and read out later
/// by [`Ring::copy_window`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub from: u64,
    pub to: u64,
    /// The caller supplied a `since` the ring cannot honour (older than its
    /// oldest byte, or beyond what was ever written — the device rebooted), so the
    /// window is the full snapshot and the client must REPLACE its text.
    pub reset: bool,
}

/// What [`Ring::copy_window`] put into the caller's buffer: `len` bytes that begin
/// at ring sequence `start`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Copied {
    pub start: u64,
    pub len: usize,
}

impl Copied {
    /// Sequence just past the copied bytes: where the next piece continues.
    pub fn end(&self) -> u64 {
        self.start + self.len as u64
    }
}

impl<const N: usize> Ring<N> {
    pub const fn new() -> Self {
        Self {
            buf: [0u8; N],
            start: 0,
            len: 0,
            wrapped: false,
            total: 0,
        }
    }

    /// Sequence number of the next byte to be pushed (offset + bytes ever pushed).
    pub fn seq(&self) -> u64 {
        self.total
    }

    /// Shift every sequence number by `by`. Call once at boot, before any client
    /// can have read a sequence, with a random value: this ring then shares no
    /// sequence range with the previous boot's, which is how a client's stale
    /// `since` is recognised as a reboot. Stored bytes and windows are unchanged.
    pub fn offset_seq(&mut self, by: u64) {
        self.total += by;
    }

    /// Sequence number of the oldest byte still held.
    fn oldest_seq(&self) -> u64 {
        self.total - self.len as u64
    }

    /// The byte with sequence `seq`; caller guarantees `oldest <= seq < total`.
    fn at(&self, seq: u64) -> u8 {
        self.buf[(self.start + (seq - self.oldest_seq()) as usize) % N]
    }

    /// Sequence just past the first `\n` in `[from, total)`, or `total` when there
    /// is none: the start of the first record that begins at or after `from`.
    fn next_line_start(&self, from: u64) -> u64 {
        let mut s = from;
        while s < self.total {
            if self.at(s) == b'\n' {
                return s + 1;
            }
            s += 1;
        }
        self.total
    }

    /// Plan the reply to "give me what is new since sequence `since`".
    ///
    /// `None` or an unusable `since` (see [`Window::reset`]) plans the full
    /// snapshot; a usable one plans only the whole lines written after it. `to` is
    /// the end of the last whole line, so a record still being written (or a
    /// record longer than the ring) is never half-sent, and handing `to` back as
    /// the next `since` never skips or repeats a byte.
    pub fn window_since(&self, since: Option<u64>) -> Window {
        let oldest = self.oldest_seq();
        let usable = matches!(since, Some(s) if s >= oldest && s <= self.total);
        let mut from = if usable { since.unwrap_or(oldest) } else { oldest };
        // Is `from` the first byte of a record? A sequence we handed out always is,
        // and `oldest` counts as one for a usable `since` (the client's sequence
        // reached it from a boundary). The full snapshot starts at `oldest`, which
        // after a wrap is usually mid-record, so there the partial lead is dropped.
        let on_boundary = if usable {
            from == oldest || self.at(from - 1) == b'\n'
        } else {
            !self.wrapped
        };
        if !on_boundary {
            from = self.next_line_start(from);
        }
        // Back `to` off the trailing partial record, if any.
        let mut to = self.total;
        while to > from && self.at(to - 1) != b'\n' {
            to -= 1;
        }
        Window {
            from,
            to,
            reset: since.is_some() && !usable,
        }
    }

    /// Copy the start of window `w` into `out`; the caller resumes the rest from
    /// [`Copied::end`], so a window larger than `out` streams out in pieces.
    ///
    /// The ring can advance between planning and copying (or between pieces); if it
    /// overwrote the head of the window, the copy starts at the first surviving
    /// whole line (`Copied::start` says where) — the client misses those few lines
    /// rather than receiving half of one. When `out` is too small only the EARLIEST
    /// whole lines that fit are copied, like [`snapshot`](Self::snapshot); `len` is
    /// 0 when not even one line fits, or the window is exhausted.
    pub fn copy_window(&self, w: &Window, out: &mut [u8]) -> Copied {
        let oldest = self.oldest_seq();
        let to = w.to.min(self.total);
        let start = if w.from < oldest {
            self.next_line_start(oldest)
        } else {
            w.from
        };
        if to <= start {
            return Copied { start, len: 0 };
        }
        let mut n = ((to - start) as usize).min(out.len());
        for (i, slot) in out[..n].iter_mut().enumerate() {
            *slot = self.at(start + i as u64);
        }
        if n < (to - start) as usize {
            // Truncated by `out`: end on the last newline that fit.
            n = out[..n].iter().rposition(|&b| b == b'\n').map_or(0, |p| p + 1);
        }
        Copied { start, len: n }
    }

    /// Append `bytes`, dropping oldest bytes if it would overflow. A record
    /// longer than `N` keeps only its last `N` bytes.
    pub fn push(&mut self, bytes: &[u8]) {
        self.total += bytes.len() as u64;
        for &b in bytes {
            let pos = (self.start + self.len) % N;
            self.buf[pos] = b;
            if self.len == N {
                // Full: advance start, overwriting the oldest byte.
                self.start = (self.start + 1) % N;
                self.wrapped = true;
            } else {
                self.len += 1;
            }
        }
    }

    /// Copy the most-recent whole lines into `out` and return the byte count.
    ///
    /// Guarantees the result is **line-aligned** (starts and ends on record
    /// boundaries) and therefore valid UTF-8 given UTF-8 records:
    /// - if the buffer has wrapped, the partially-overwritten leading record is
    ///   dropped;
    /// - the trailing bytes are truncated to the last newline, so an `out`
    ///   smaller than the stored content yields whole lines only.
    ///
    /// Returns `0` when no complete line is available (e.g. a wrapped buffer
    /// holding a single record longer than `N`, or an `out` too small for even
    /// one line). When `out` is smaller than the stored content, the EARLIEST
    /// whole lines that fit are returned.
    pub fn snapshot(&self, out: &mut [u8]) -> usize {
        // Linearize oldest-first into out, truncated to out's capacity.
        let cap = out.len().min(self.len);
        for i in 0..cap {
            out[i] = self.buf[(self.start + i) % N];
        }

        // Drop a partial leading record only if the buffer has actually wrapped.
        let begin = if self.wrapped {
            match out[..cap].iter().position(|&b| b == b'\n') {
                Some(nl) => nl + 1,
                None => return 0, // no complete line present
            }
        } else {
            0
        };

        // Keep whole lines only: end at the last newline in the remaining window.
        let end = match out[begin..cap].iter().rposition(|&b| b == b'\n') {
            Some(rel) => begin + rel + 1,
            None => return 0,
        };

        out.copy_within(begin..end, 0);
        end - begin
    }
}

impl<const N: usize> Default for Ring<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_and_snapshot_below_capacity() {
        let mut r: Ring<64> = Ring::new();
        r.push(b"hello\n");
        r.push(b"world\n");
        let mut out = [0u8; 64];
        let n = r.snapshot(&mut out);
        assert_eq!(&out[..n], b"hello\nworld\n");
    }

    #[test]
    fn exact_capacity_fill_keeps_all_lines() {
        // total pushed == N with NO overflow: nothing must be dropped.
        let mut r: Ring<12> = Ring::new();
        r.push(b"hello\nworld\n"); // exactly 12 bytes
        let mut out = [0u8; 12];
        let n = r.snapshot(&mut out);
        assert_eq!(&out[..n], b"hello\nworld\n");
    }

    #[test]
    fn wrap_drops_oldest_and_partial_leading_line() {
        // Capacity 16: four 5-byte records (20 bytes) -> wraps.
        let mut r: Ring<16> = Ring::new();
        r.push(b"aaaa\n");
        r.push(b"bbbb\n");
        r.push(b"cccc\n");
        r.push(b"dddd\n");
        let mut out = [0u8; 16];
        let n = r.snapshot(&mut out);
        let s = core::str::from_utf8(&out[..n]).unwrap();
        assert_eq!(s, "bbbb\ncccc\ndddd\n");
    }

    #[test]
    fn wrapped_with_no_complete_line_returns_zero() {
        // A single record longer than N leaves no newline in the ring.
        let mut r: Ring<8> = Ring::new();
        r.push(b"abcdefghij"); // 10 bytes, no newline, wraps
        let mut out = [0u8; 8];
        let n = r.snapshot(&mut out);
        assert_eq!(n, 0);
    }

    // --- sequence / incremental window -------------------------------------

    /// Read the window planned for `since` as text.
    fn read<const N: usize>(r: &Ring<N>, since: Option<u64>) -> (std::string::String, Window) {
        let w = r.window_since(since);
        let mut out = [0u8; 64];
        let c = r.copy_window(&w, &mut out);
        (std::string::String::from_utf8(out[..c.len].to_vec()).unwrap(), w)
    }

    #[test]
    fn seq_counts_every_byte_pushed_across_wraps() {
        let mut r: Ring<8> = Ring::new();
        assert_eq!(r.seq(), 0);
        r.push(b"abc\n");
        assert_eq!(r.seq(), 4);
        r.push(b"defg\nhij\n"); // wraps the 8-byte ring
        assert_eq!(r.seq(), 13);
        r.push(b"0123456789abcdef\n"); // a record longer than the ring
        assert_eq!(r.seq(), 30);
    }

    #[test]
    fn since_none_matches_snapshot() {
        // The incremental path with no `since` must be the old full snapshot, for
        // every fill level including exact-capacity and wrapped.
        for pushes in 0..9 {
            let mut r: Ring<24> = Ring::new();
            for i in 0..pushes {
                r.push(std::format!("line{}\n", i * 7).as_bytes());
            }
            let mut snap = [0u8; 24];
            let n = r.snapshot(&mut snap);
            let (text, w) = read(&r, None);
            assert_eq!(text.as_bytes(), &snap[..n], "pushes={pushes}");
            assert!(!w.reset, "no `since` is a first fetch, not a reset");
        }
    }

    #[test]
    fn since_returns_only_new_whole_lines() {
        let mut r: Ring<64> = Ring::new();
        r.push(b"one\ntwo\n");
        let (full, w) = read(&r, None);
        assert_eq!(full, "one\ntwo\n");
        assert_eq!(w.to, r.seq());
        r.push(b"three\n");
        let (new, w2) = read(&r, Some(w.to));
        assert_eq!(new, "three\n");
        assert!(!w2.reset);
        assert_eq!(w2.to, r.seq());
    }

    #[test]
    fn since_equal_to_seq_is_empty_and_stable() {
        let mut r: Ring<64> = Ring::new();
        r.push(b"one\n");
        let (text, w) = read(&r, Some(r.seq()));
        assert_eq!(text, "");
        assert_eq!((w.from, w.to, w.reset), (4, 4, false));
    }

    #[test]
    fn since_beyond_seq_means_reboot_and_resets() {
        let mut r: Ring<64> = Ring::new();
        r.push(b"fresh boot\n");
        let (text, w) = read(&r, Some(5_000));
        assert_eq!(text, "fresh boot\n");
        assert!(w.reset);
        assert_eq!(w.to, r.seq());
    }

    #[test]
    fn stale_since_from_a_previous_boot_resets_once_the_sequence_is_offset() {
        // Previous boot: the client caught up at a small sequence.
        let mut prev: Ring<64> = Ring::new();
        prev.offset_seq(7 << 16);
        prev.push(b"old boot\n");
        let held = prev.seq();

        // New boot, already MORE log than `held - offset`: without its own random
        // offset `held` would land inside this ring's window and the client would
        // append the new boot's tail to the old text.
        let mut r: Ring<64> = Ring::new();
        r.offset_seq(123 << 16);
        r.push(b"new boot line 1\nnew boot line 2\n");
        let (text, w) = read(&r, Some(held));
        assert!(w.reset);
        assert_eq!(text, "new boot line 1\nnew boot line 2\n");

        // Following the new boot from its own sequence is unaffected by the offset.
        let caught_up = r.seq();
        r.push(b"line 3\n");
        let (text, w) = read(&r, Some(caught_up));
        assert!(!w.reset);
        assert_eq!(text, "line 3\n");
        assert_eq!(w.to, (123 << 16) + 39);
    }

    #[test]
    fn since_older_than_oldest_byte_resets_to_full_snapshot() {
        let mut r: Ring<16> = Ring::new();
        r.push(b"aaaa\nbbbb\n");
        let held = r.seq(); // the client is caught up here
        // 3 more records overwrite everything the client could resume from.
        r.push(b"cccc\ndddd\neeee\n");
        let (text, w) = read(&r, Some(held - 5));
        assert!(w.reset);
        assert_eq!(text, "cccc\ndddd\neeee\n");
    }

    #[test]
    fn since_exactly_at_oldest_after_wrap_is_not_a_reset() {
        // The client's sequence is a record boundary; once the ring has wrapped
        // until that boundary is the oldest byte, nothing was lost.
        let mut r: Ring<15> = Ring::new();
        r.push(b"aaaa\n");
        let held = r.seq();
        r.push(b"bbbb\ncccc\ndddd\n"); // total 20, len 15 -> oldest == 5 == held
        assert_eq!(r.oldest_seq(), held);
        let (text, w) = read(&r, Some(held));
        assert!(!w.reset);
        assert_eq!(text, "bbbb\ncccc\ndddd\n");
    }

    #[test]
    fn full_snapshot_after_wrap_drops_the_partial_leading_record() {
        let mut r: Ring<16> = Ring::new();
        r.push(b"aaaa\nbbbb\ncccc\ndddd\n"); // oldest byte is mid-"aaaa"/"bbbb"
        let (text, w) = read(&r, None);
        assert_eq!(text, "bbbb\ncccc\ndddd\n");
        assert_eq!(w.from, 5);
    }

    #[test]
    fn mid_record_since_realigns_to_the_next_line() {
        // A sequence that is not a boundary must not emit half a line.
        let mut r: Ring<64> = Ring::new();
        r.push(b"alpha\nbeta\ngamma\n");
        let (text, w) = read(&r, Some(8)); // inside "beta"
        assert_eq!(text, "gamma\n");
        assert!(!w.reset);
    }

    #[test]
    fn trailing_partial_record_is_held_back_until_complete() {
        let mut r: Ring<64> = Ring::new();
        r.push(b"done\npart");
        let (text, w) = read(&r, None);
        assert_eq!(text, "done\n");
        assert_eq!(w.to, 5, "seq stops at the last whole line");
        r.push(b"ial\n");
        let (text, w2) = read(&r, Some(w.to));
        assert_eq!(text, "partial\n");
        assert_eq!(w2.to, r.seq());
    }

    #[test]
    fn record_longer_than_ring_yields_empty_window() {
        let mut r: Ring<8> = Ring::new();
        r.push(b"abcdefghijkl"); // no newline, wraps
        let (text, w) = read(&r, None);
        assert_eq!(text, "");
        assert!(w.to >= w.from);
    }

    #[test]
    fn window_overwritten_between_plan_and_copy_starts_on_a_line() {
        let mut r: Ring<16> = Ring::new();
        r.push(b"aaaa\nbbbb\ncccc\n");
        let w = r.window_since(None); // plan: everything
        r.push(b"dddd\n"); // ring advances before the body is read
        let mut out = [0u8; 16];
        let n = r.copy_window(&w, &mut out).len;
        // `aaaa` is gone and `bbbb` is partly overwritten: only whole lines remain,
        // and nothing past the planned `to` leaks in.
        let s = core::str::from_utf8(&out[..n]).unwrap();
        assert!(s == "cccc\n" || s == "bbbb\ncccc\n", "got {s:?}");
    }

    #[test]
    fn window_streams_out_in_small_pieces_without_loss_or_repeat() {
        // The device copies through a small buffer; pieces must be whole lines
        // and chain exactly via `end()`.
        let mut r: Ring<128> = Ring::new();
        let mut all = std::string::String::new();
        for i in 0..9 {
            let line = std::format!("record-{i}\n");
            all.push_str(&line);
            r.push(line.as_bytes());
        }
        let w = r.window_since(None);
        let mut piece = [0u8; 25]; // a few lines per piece
        let mut got = std::string::String::new();
        let mut pos = w.from;
        let mut pieces = 0;
        while pos < w.to {
            let c = r.copy_window(&Window { from: pos, ..w }, &mut piece);
            assert!(c.len > 0, "a piece always holds at least one line");
            assert_eq!(c.start, pos);
            assert!(piece[..c.len].ends_with(b"\n"));
            got.push_str(core::str::from_utf8(&piece[..c.len]).unwrap());
            pos = c.end();
            pieces += 1;
        }
        assert_eq!(got, all);
        assert!(pieces > 1);
    }

    #[test]
    fn piece_after_overwrite_reports_where_it_resumed() {
        let mut r: Ring<16> = Ring::new();
        r.push(b"aaaa\nbbbb\ncccc\n");
        let w = r.window_since(None);
        r.push(b"dddd\neeee\n"); // evicts everything up to the middle of "cccc"
        let mut out = [0u8; 16];
        let c = r.copy_window(&Window { from: 5, ..w }, &mut out);
        assert!(c.start > 5, "resumed past the lost bytes");
        assert!(c.len == 0 || out[..c.len].ends_with(b"\n"));
    }

    #[test]
    fn follower_reassembles_the_stream_without_gaps_or_repeats() {
        // Poll between uneven bursts; as long as the follower is never lapped, the
        // concatenation of replies is exactly the stream pushed.
        let mut r: Ring<48> = Ring::new();
        let mut all = std::string::String::new();
        let mut got = std::string::String::new();
        let mut since: Option<u64> = None;
        for burst in 0..40u32 {
            for k in 0..(burst % 3) {
                let line = std::format!("b{burst}l{k}\n");
                all.push_str(&line);
                r.push(line.as_bytes());
            }
            let (text, w) = read(&r, since);
            assert!(!w.reset || since.is_none());
            got.push_str(&text);
            since = Some(w.to);
        }
        assert_eq!(got, all);
    }

    #[test]
    fn small_out_returns_only_whole_lines() {
        // out smaller than the single stored line -> no complete line fits.
        let mut r: Ring<64> = Ring::new();
        r.push(b"line-one\n"); // 9 bytes, newline at index 8
        let mut out = [0u8; 4];
        let n = r.snapshot(&mut out);
        assert_eq!(n, 0);
    }
}
