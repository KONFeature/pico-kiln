// Pure helpers for the native monitor payloads (no Tauri imports, unit-tested).

import { PicoAPIError } from "@/lib/pico/client";
import type { KilnStatus } from "@/lib/pico/types";

/** `get_kiln_status` payload: the raw firmware status plus how fresh it is. */
export interface KilnSnapshot {
	status: KilnStatus;
	/** Consecutive polls failed: `status` is a last-known reading, not live. */
	stale: boolean;
	/** Age of `status` in ms. */
	ageMs: number;
}

/** Thrown instead of returning a frozen reading once the kiln stops answering. */
export class KilnUnreachableError extends PicoAPIError {
	constructor(ageMs: number) {
		super(`Kiln unreachable (last reading ${formatAge(ageMs)} ago)`);
		this.name = "KilnUnreachableError";
	}
}

export function formatAge(ageMs: number): string {
	const s = Math.max(0, Math.round(ageMs / 1000));
	if (s < 90) return `${s}s`;
	const m = Math.round(s / 60);
	if (m < 90) return `${m} min`;
	return `${Math.floor(m / 60)} h ${m % 60} min`;
}

/**
 * Turn a snapshot into a status for the query cache. A stale snapshot throws,
 * so react-query keeps the last data but flips to its error state and the UI
 * shows its "connection lost" banner instead of a frozen RUNNING temperature.
 */
export function unwrapSnapshot(
	snapshot: KilnSnapshot | null,
): KilnStatus | null {
	if (!snapshot) return null;
	if (snapshot.stale) throw new KilnUnreachableError(snapshot.ageMs);
	return snapshot.status;
}

/**
 * Merge a freshly fetched history tail with samples the live event stream
 * delivered meanwhile (newer than the fetch), capped to `max`.
 */
export function mergeHistory<T extends { t: number }>(
	fetched: T[],
	live: T[],
	max: number,
): T[] {
	const lastT = fetched.length ? fetched[fetched.length - 1].t : -Infinity;
	const merged = [...fetched, ...live.filter((s) => s.t > lastT)];
	return merged.length > max ? merged.slice(merged.length - max) : merged;
}

/** Append one live sample, ignoring a duplicate of the newest one. */
export function appendSample<T extends { t: number }>(
	prev: T[],
	sample: T,
	max: number,
): T[] {
	if (prev.length && prev[prev.length - 1].t >= sample.t) return prev;
	const next = [...prev, sample];
	return next.length > max ? next.slice(next.length - max) : next;
}
