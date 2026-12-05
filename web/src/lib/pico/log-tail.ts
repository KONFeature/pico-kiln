// Accumulates the live log tail across incremental GET /api/logs polls.

import type { LogChunk } from "./types";

/**
 * Cap on the kept text, in characters. The firmware ring is 8 KiB, so 16 KiB
 * keeps about twice what a full snapshot shows without growing for as long as the
 * tab stays open.
 */
export const LOG_TAIL_MAX_CHARS = 16 * 1024;

export interface LogTail {
	text: string;
	/** Sequence to resume from; null when the firmware has no incremental logs. */
	seq: number | null;
	/** Base URL the text came from, so a device switch never appends to old text. */
	origin: string;
}

/** The `since` to ask for next, or undefined for a full fetch. */
export function sinceFor(
	prev: LogTail | undefined,
	origin: string,
): number | undefined {
	return prev && prev.origin === origin && prev.seq !== null
		? prev.seq
		: undefined;
}

/** Drop the oldest text, cutting on a line boundary so no line is shown torn. */
export function trimToLines(text: string, max: number): string {
	if (text.length <= max) return text;
	const cut = text.length - max;
	return text.slice(text.indexOf("\n", cut - 1) + 1 || text.length);
}

/**
 * Fold one poll into the kept tail.
 *
 * Replace (the pre-incremental behaviour) when there is nothing to append to,
 * the firmware reports a reset (the device rebooted or the ring lapped us), or it
 * sent no sequence at all (older firmware, or a browser that cannot read the
 * header). Otherwise append.
 */
export function mergeLogChunk(
	prev: LogTail | undefined,
	chunk: LogChunk,
	origin: string,
	max = LOG_TAIL_MAX_CHARS,
): LogTail {
	const append =
		prev !== undefined &&
		prev.origin === origin &&
		prev.seq !== null &&
		chunk.seq !== null &&
		!chunk.reset;
	const text = append ? prev.text + chunk.text : chunk.text;
	return { text: trimToLines(text, max), seq: chunk.seq, origin };
}
