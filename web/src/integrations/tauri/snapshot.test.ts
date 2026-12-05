import { describe, expect, it } from "vitest";
import type { KilnStatus } from "@/lib/pico/types";
import {
	appendSample,
	formatAge,
	KilnUnreachableError,
	mergeHistory,
	unwrapSnapshot,
} from "./snapshot";

const status = { state: "RUNNING", current_temp: 1000 } as KilnStatus;

describe("unwrapSnapshot", () => {
	it("returns null before the first poll", () => {
		expect(unwrapSnapshot(null)).toBeNull();
	});

	it("returns the raw status while fresh", () => {
		expect(unwrapSnapshot({ status, stale: false, ageMs: 1200 })).toBe(status);
	});

	it("throws instead of returning a frozen reading when stale", () => {
		expect(() =>
			unwrapSnapshot({ status, stale: true, ageMs: 190_000 }),
		).toThrow(KilnUnreachableError);
		expect(() =>
			unwrapSnapshot({ status, stale: true, ageMs: 190_000 }),
		).toThrow(/3 min ago/);
	});
});

describe("formatAge", () => {
	it("scales seconds, minutes, hours", () => {
		expect(formatAge(15_000)).toBe("15s");
		expect(formatAge(180_000)).toBe("3 min");
		expect(formatAge(2 * 3600_000 + 5 * 60_000)).toBe("2 h 5 min");
	});
});

describe("history merging", () => {
	const s = (t: number) => ({ t });

	it("keeps live samples newer than the fetched tail", () => {
		expect(mergeHistory([s(1), s(2)], [s(2), s(3)], 10)).toEqual([
			s(1),
			s(2),
			s(3),
		]);
	});

	it("caps to the newest max samples", () => {
		expect(mergeHistory([s(1), s(2), s(3)], [s(4)], 2)).toEqual([s(3), s(4)]);
	});

	it("appends only advancing samples", () => {
		expect(appendSample([s(1)], s(1), 5)).toEqual([s(1)]);
		expect(appendSample([s(2)], s(1), 5)).toEqual([s(2)]);
		expect(appendSample([s(1)], s(2), 5)).toEqual([s(1), s(2)]);
		expect(appendSample([s(1), s(2)], s(3), 2)).toEqual([s(2), s(3)]);
	});
});
