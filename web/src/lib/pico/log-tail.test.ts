import { describe, expect, it } from "vitest";
import { mergeLogChunk, sinceFor, trimToLines } from "./log-tail";
import type { LogChunk } from "./types";

const ORIGIN = "http://kiln.local";
const chunk = (text: string, seq: number | null, reset = false): LogChunk => ({
	text,
	seq,
	reset,
});

describe("mergeLogChunk", () => {
	it("starts from the first full fetch", () => {
		const tail = mergeLogChunk(undefined, chunk("a\nb\n", 4), ORIGIN);
		expect(tail).toEqual({ text: "a\nb\n", seq: 4, origin: ORIGIN });
		expect(sinceFor(undefined, ORIGIN)).toBeUndefined();
	});

	it("appends later polls and resumes from the newest sequence", () => {
		let tail = mergeLogChunk(undefined, chunk("a\n", 2), ORIGIN);
		expect(sinceFor(tail, ORIGIN)).toBe(2);
		tail = mergeLogChunk(tail, chunk("b\n", 4), ORIGIN);
		tail = mergeLogChunk(tail, chunk("", 4), ORIGIN);
		expect(tail.text).toBe("a\nb\n");
		expect(sinceFor(tail, ORIGIN)).toBe(4);
	});

	it("replaces the text on a reset (reboot or ring lapped the client)", () => {
		const tail = mergeLogChunk(
			{ text: "old\n", seq: 9_000, origin: ORIGIN },
			chunk("fresh boot\n", 11, true),
			ORIGIN,
		);
		expect(tail).toEqual({ text: "fresh boot\n", seq: 11, origin: ORIGIN });
	});

	it("behaves exactly as before against firmware with no sequence", () => {
		let tail = mergeLogChunk(undefined, chunk("a\nb\n", null), ORIGIN);
		expect(sinceFor(tail, ORIGIN)).toBeUndefined();
		tail = mergeLogChunk(tail, chunk("a\nb\nc\n", null), ORIGIN);
		expect(tail.text).toBe("a\nb\nc\n");
		expect(sinceFor(tail, ORIGIN)).toBeUndefined();
	});

	it("falls back to replacing when the header disappears mid-session", () => {
		const prev = { text: "a\n", seq: 2, origin: ORIGIN };
		expect(mergeLogChunk(prev, chunk("x\ny\n", null), ORIGIN).text).toBe(
			"x\ny\n",
		);
	});

	it("never appends one device's text to another's", () => {
		const prev = { text: "other kiln\n", seq: 50, origin: "http://a" };
		expect(sinceFor(prev, "http://b")).toBeUndefined();
		const tail = mergeLogChunk(prev, chunk("mine\n", 5), "http://b");
		expect(tail.text).toBe("mine\n");
	});

	it("caps the kept text on a line boundary", () => {
		const tail = mergeLogChunk(
			{ text: "aaaa\nbbbb\n", seq: 10, origin: ORIGIN },
			chunk("cccc\n", 15),
			ORIGIN,
			12,
		);
		expect(tail.text).toBe("bbbb\ncccc\n");
		expect(tail.seq).toBe(15);
	});
});

describe("trimToLines", () => {
	it("leaves short text alone", () => {
		expect(trimToLines("a\nb\n", 10)).toBe("a\nb\n");
	});

	it("keeps a line that starts exactly at the cut", () => {
		expect(trimToLines("aaaa\nbbbb\n", 5)).toBe("bbbb\n");
	});

	it("drops a torn first line", () => {
		expect(trimToLines("aaaa\nbbbb\ncccc\n", 11)).toBe("bbbb\ncccc\n");
	});

	it("returns nothing when no whole line survives", () => {
		expect(trimToLines("abcdefghij", 4)).toBe("");
	});
});
