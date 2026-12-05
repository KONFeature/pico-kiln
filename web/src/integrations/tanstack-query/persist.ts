// Persistence glue for the TanStack Query cache (localStorage).
//
// The cache is re-saved on EVERY query-cache event, including the status poll
// (every 2-30 s) that is deliberately not persisted. Without the guards below
// each of those events re-serialised and rewrote every cached file body.

import type { Query } from "@tanstack/react-query";
import type {
	PersistedClient,
	Persister,
} from "@tanstack/react-query-persist-client";

/**
 * Cached file bodies above this size are kept in memory only. Profiles are a
 * few KiB; a multi-hundred-KiB run CSV would blow the ~5 MiB localStorage
 * quota (a failed write silently stops ALL persistence, profiles included) and
 * cost a full re-serialisation on every save.
 */
export const MAX_PERSISTED_FILE_CONTENT_CHARS = 64 * 1024;

export function shouldDehydrateQuery(query: Query): boolean {
	const head = query.queryKey[0];
	if (head === "files") return true;
	if (head === "file-content") {
		const data = query.state.data;
		return (
			typeof data !== "string" ||
			data.length <= MAX_PERSISTED_FILE_CONTENT_CHARS
		);
	}
	// Don't persist status or other real-time queries
	return false;
}

/**
 * The persister already hands `storage` a JSON string, so store it as-is.
 * (Earlier builds JSON.stringify'd that string again, escaping every quote and
 * parsing it back on load; such legacy values start with `"` and are unwrapped
 * on read so existing caches keep working.)
 */
export const localStorageStorage = {
	getItem: (key: string): string | null => {
		const raw = localStorage.getItem(key);
		if (raw?.startsWith('"')) {
			try {
				const unwrapped: unknown = JSON.parse(raw);
				if (typeof unwrapped === "string") return unwrapped;
			} catch {
				// fall through to the raw value
			}
		}
		return raw;
	},
	setItem: (key: string, value: string): void => {
		localStorage.setItem(key, value);
	},
	removeItem: (key: string): void => {
		localStorage.removeItem(key);
	},
};

function signature(client: PersistedClient): string {
	const { queries, mutations } = client.clientState;
	let sig = `${mutations.length}`;
	for (const q of queries) {
		sig += `|${q.queryHash}:${q.state.dataUpdatedAt}`;
	}
	return sig;
}

/**
 * Re-save an unchanged cache at least this often: each save stamps the
 * timestamp that `maxAge` (7 days) is checked against on restore, so a cache
 * that is never rewritten would eventually be discarded.
 */
export const UNCHANGED_RESAVE_MS = 1000 * 60 * 60 * 24;

/**
 * Skip saves whose persisted content cannot have changed (same queries, same
 * `dataUpdatedAt`), e.g. the cache event fired by a status poll or a
 * fetch-state flip. Dehydrating is cheap; serialising + writing is not.
 */
export function skipUnchangedSaves(
	inner: Persister,
	now: () => number = Date.now,
): Persister {
	let lastSignature: string | undefined;
	let lastSavedAt = 0;
	return {
		persistClient: (client) => {
			const next = signature(client);
			const t = now();
			if (next === lastSignature && t - lastSavedAt < UNCHANGED_RESAVE_MS) {
				return;
			}
			lastSignature = next;
			lastSavedAt = t;
			return inner.persistClient(client);
		},
		restoreClient: () => inner.restoreClient(),
		removeClient: () => {
			lastSignature = undefined;
			return inner.removeClient();
		},
	};
}
