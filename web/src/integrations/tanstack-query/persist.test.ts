// @vitest-environment jsdom
import { createAsyncStoragePersister } from "@tanstack/query-async-storage-persister";
import { QueryClient } from "@tanstack/react-query";
import { persistQueryClient } from "@tanstack/react-query-persist-client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
	localStorageStorage,
	MAX_PERSISTED_FILE_CONTENT_CHARS,
	shouldDehydrateQuery,
	skipUnchangedSaves,
	UNCHANGED_RESAVE_MS,
} from "./persist";

const KEY = "REACT_QUERY_OFFLINE_CACHE";

beforeEach(() => {
	localStorage.clear();
	vi.useFakeTimers();
});
afterEach(() => {
	vi.useRealTimers();
});

function setup() {
	const writes = vi.spyOn(Storage.prototype, "setItem");
	// No GC: a removed query is a legitimate save and would blur the counts.
	const queryClient = new QueryClient({
		defaultOptions: { queries: { gcTime: Number.POSITIVE_INFINITY } },
	});
	const persister = skipUnchangedSaves(
		createAsyncStoragePersister({ storage: localStorageStorage }),
	);
	const [unsubscribe] = persistQueryClient({
		queryClient,
		persister,
		dehydrateOptions: { shouldDehydrateQuery },
	});
	return { writes, queryClient, unsubscribe };
}

describe("shouldDehydrateQuery", () => {
	const q = (queryKey: unknown[], data?: unknown) =>
		({ queryKey, state: { data } }) as never;

	it("persists file listings and small file bodies only", () => {
		expect(shouldDehydrateQuery(q(["files", "profiles"], {}))).toBe(true);
		expect(
			shouldDehydrateQuery(q(["file-content", "profiles", "a"], "{}")),
		).toBe(true);
		expect(shouldDehydrateQuery(q(["pico", "status"], {}))).toBe(false);
		expect(shouldDehydrateQuery(q(["pico", "config"], {}))).toBe(false);
	});

	it("keeps oversized file bodies out of localStorage", () => {
		const big = "x".repeat(MAX_PERSISTED_FILE_CONTENT_CHARS + 1);
		expect(
			shouldDehydrateQuery(q(["file-content", "logs", "run.csv"], big)),
		).toBe(false);
	});
});

describe("localStorageStorage", () => {
	it("stores the persister's JSON string verbatim", () => {
		localStorageStorage.setItem(KEY, '{"a":"b"}');
		expect(localStorage.getItem(KEY)).toBe('{"a":"b"}');
		expect(localStorageStorage.getItem(KEY)).toBe('{"a":"b"}');
	});

	it("still reads the legacy double-encoded value", () => {
		localStorage.setItem(KEY, JSON.stringify('{"a":"b"}'));
		expect(localStorageStorage.getItem(KEY)).toBe('{"a":"b"}');
	});

	it("returns null when nothing is stored", () => {
		expect(localStorageStorage.getItem(KEY)).toBeNull();
	});
});

describe("skipUnchangedSaves", () => {
	it("does not rewrite the cache on non-persisted (status) updates", async () => {
		const { writes, queryClient, unsubscribe } = setup();
		await vi.advanceTimersByTimeAsync(0);
		queryClient.setQueryData(["file-content", "profiles", "a.json"], "{}");
		await vi.advanceTimersByTimeAsync(1100);
		const afterFile = writes.mock.calls.length;
		expect(afterFile).toBeGreaterThanOrEqual(1);

		for (let i = 0; i < 30; i++) {
			queryClient.setQueryData(["pico", "status"], { t: i });
			await vi.advanceTimersByTimeAsync(2000);
		}
		expect(writes.mock.calls.length).toBe(afterFile);

		queryClient.setQueryData(["file-content", "profiles", "b.json"], "{}");
		await vi.advanceTimersByTimeAsync(1100);
		expect(writes.mock.calls.length).toBeGreaterThan(afterFile);
		unsubscribe();
	});

	it("re-saves an unchanged cache once a day to keep maxAge fresh", async () => {
		const { writes, queryClient, unsubscribe } = setup();
		await vi.advanceTimersByTimeAsync(0);
		queryClient.setQueryData(["files", "profiles"], { files: ["a"] });
		await vi.advanceTimersByTimeAsync(1100);
		const afterFile = writes.mock.calls.length;

		await vi.advanceTimersByTimeAsync(UNCHANGED_RESAVE_MS - 60_000);
		queryClient.setQueryData(["pico", "status"], { t: 1 });
		await vi.advanceTimersByTimeAsync(1100);
		expect(writes.mock.calls.length).toBe(afterFile);

		await vi.advanceTimersByTimeAsync(60_000);
		queryClient.setQueryData(["pico", "status"], { t: 2 });
		await vi.advanceTimersByTimeAsync(1100);
		expect(writes.mock.calls.length).toBe(afterFile + 1);
		unsubscribe();
	});

	it("round-trips through restore", async () => {
		const first = setup();
		await vi.advanceTimersByTimeAsync(0);
		first.queryClient.setQueryData(["files", "profiles"], { files: ["a"] });
		await vi.advanceTimersByTimeAsync(1100);
		first.unsubscribe();

		const second = setup();
		await vi.advanceTimersByTimeAsync(0);
		expect(second.queryClient.getQueryData(["files", "profiles"])).toEqual({
			files: ["a"],
		});
		second.unsubscribe();
	});
});
