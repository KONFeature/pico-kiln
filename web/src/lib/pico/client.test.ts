import { afterEach, describe, expect, it, vi } from "vitest";
import { PicoAPIClient } from "./client";
import type { FileMetadata } from "./types";

const json = (body: unknown) =>
	new Response(JSON.stringify(body), {
		headers: { "content-type": "application/json" },
	});

const file = (i: number): FileMetadata => ({
	name: `log_${String(i).padStart(4, "0")}.csv`,
	size: 100 + i,
	modified: 1000 + i,
});

/** A fake directory of `n` files served the way the firmware pages it. */
function pagedFirmware(n: number, pageSize = 32) {
	const all = Array.from({ length: n }, (_, i) => file(i));
	return vi.fn(async (url: string | URL | Request) => {
		const offset = Number(new URL(String(url)).searchParams.get("offset") ?? 0);
		const files = all.slice(offset, offset + pageSize);
		const end = offset + files.length;
		const complete = end >= all.length;
		return json({
			directory: "logs",
			files,
			count: files.length,
			offset,
			next_offset: complete ? null : end,
			complete,
		});
	});
}

afterEach(() => {
	vi.unstubAllGlobals();
});

describe("PicoAPIClient.listFiles", () => {
	it("follows next_offset until the listing is complete, in order", async () => {
		const fetchMock = pagedFirmware(70);
		vi.stubGlobal("fetch", fetchMock);
		const res = await new PicoAPIClient("http://kiln").listFiles("logs");
		expect(res.files.map((f) => f.name)).toEqual(
			Array.from({ length: 70 }, (_, i) => file(i).name),
		);
		expect(res.count).toBe(70);
		expect(res.complete).toBe(true);
		expect(res.next_offset).toBeNull();
		expect(fetchMock).toHaveBeenCalledTimes(3);
		expect(String(fetchMock.mock.calls[0][0])).toBe(
			"http://kiln/api/files/logs",
		);
		expect(String(fetchMock.mock.calls[2][0])).toBe(
			"http://kiln/api/files/logs?offset=64",
		);
	});

	it("makes a single request for a one-page directory", async () => {
		const fetchMock = pagedFirmware(5);
		vi.stubGlobal("fetch", fetchMock);
		const res = await new PicoAPIClient("http://kiln").listFiles("logs");
		expect(res.files).toHaveLength(5);
		expect(fetchMock).toHaveBeenCalledTimes(1);
	});

	it("passes a legacy response (no paging fields) through untouched", async () => {
		const legacy = {
			directory: "logs",
			files: [file(0), file(1)],
			count: 2,
		};
		const fetchMock = vi.fn(async () => json(legacy));
		vi.stubGlobal("fetch", fetchMock);
		const res = await new PicoAPIClient("http://kiln").listFiles("logs");
		expect(res).toEqual(legacy);
		expect(fetchMock).toHaveBeenCalledTimes(1);
	});

	it("drops a duplicate when a file shifted between pages", async () => {
		const pages = [
			{ files: [file(0), file(1)], next_offset: 2, complete: false },
			{ files: [file(1), file(2)], next_offset: null, complete: true },
		];
		let i = 0;
		vi.stubGlobal(
			"fetch",
			vi.fn(async () => json({ directory: "logs", count: 2, ...pages[i++] })),
		);
		const res = await new PicoAPIClient("http://kiln").listFiles("logs");
		expect(res.files.map((f) => f.name)).toEqual([
			file(0).name,
			file(1).name,
			file(2).name,
		]);
	});

	it("stops, and says the listing is incomplete, if the server never advances", async () => {
		const fetchMock = vi.fn(async () =>
			json({
				directory: "logs",
				files: [file(0)],
				count: 1,
				next_offset: 1,
				complete: false,
			}),
		);
		vi.stubGlobal("fetch", fetchMock);
		const res = await new PicoAPIClient("http://kiln").listFiles("logs");
		expect(res.complete).toBe(false);
		expect(fetchMock).toHaveBeenCalledTimes(2);
	});

	it("caps the number of pages", async () => {
		let offset = 0;
		const fetchMock = vi.fn(async () => {
			const files = [file(offset)];
			offset += 1;
			return json({
				directory: "logs",
				files,
				count: 1,
				next_offset: offset,
				complete: false,
			});
		});
		vi.stubGlobal("fetch", fetchMock);
		const res = await new PicoAPIClient("http://kiln").listFiles("logs");
		expect(fetchMock).toHaveBeenCalledTimes(64);
		expect(res.complete).toBe(false);
		expect(res.next_offset).not.toBeNull();
	});
});

describe("PicoAPIClient.getLogs", () => {
	const text = (body: string, headers: Record<string, string> = {}) =>
		new Response(body, { headers });

	it("reads the sequence and reset headers", async () => {
		const fetchMock = vi.fn(async (_url: string) =>
			text("a\n", { "X-Log-Seq": "42", "X-Log-Reset": "1" }),
		);
		vi.stubGlobal("fetch", fetchMock);
		const chunk = await new PicoAPIClient("http://kiln").getLogs(7);
		expect(chunk).toEqual({ text: "a\n", seq: 42, reset: true });
		expect(String(fetchMock.mock.calls[0][0])).toBe(
			"http://kiln/api/logs?since=7",
		);
	});

	it("does a plain full fetch when no sequence is held", async () => {
		const fetchMock = vi.fn(async (_url: string) =>
			text("a\n", { "X-Log-Seq": "2" }),
		);
		vi.stubGlobal("fetch", fetchMock);
		const chunk = await new PicoAPIClient("http://kiln").getLogs();
		expect(chunk).toEqual({ text: "a\n", seq: 2, reset: false });
		expect(String(fetchMock.mock.calls[0][0])).toBe("http://kiln/api/logs");
	});

	it("reports seq null against firmware without the header", async () => {
		vi.stubGlobal(
			"fetch",
			vi.fn(async () => text("old firmware\n")),
		);
		const chunk = await new PicoAPIClient("http://kiln").getLogs();
		expect(chunk).toEqual({ text: "old firmware\n", seq: null, reset: false });
	});

	it("ignores a malformed sequence header", async () => {
		vi.stubGlobal(
			"fetch",
			vi.fn(async () => text("x\n", { "X-Log-Seq": "abc" })),
		);
		const chunk = await new PicoAPIClient("http://kiln").getLogs();
		expect(chunk.seq).toBeNull();
	});
});
