// React hooks over the native kiln monitor. No-ops on the plain web build.
//
// Data flow is "initial fetch + events": subscribe first, then fetch, so
// nothing emitted in between is lost, and re-fetch when the webview becomes
// visible again (a suspended/backgrounded webview can miss events).

import { useEffect, useRef, useState } from "react";
import type { TempSample } from "@/components/routes/control/temperature-history";
import {
	getKilnHistory,
	getMonitoringStatus,
	isTauri,
	type MonitoringStatus,
	onKilnMonitoring,
	onKilnSample,
} from "./kiln-monitor";
import { appendSample, mergeHistory } from "./snapshot";

const MAX_SAMPLES = 240;

/**
 * Run `callback` when the app comes back to the foreground (tab/webview becomes
 * visible, window regains focus). Events emitted while the webview was
 * suspended are not replayed, so consumers re-read the native state here.
 */
export function useOnResume(callback: () => void): void {
	const ref = useRef(callback);
	ref.current = callback;

	useEffect(() => {
		if (!isTauri()) return;
		const onVisible = () => {
			if (document.visibilityState === "visible") ref.current();
		};
		document.addEventListener("visibilitychange", onVisible);
		window.addEventListener("focus", onVisible);
		return () => {
			document.removeEventListener("visibilitychange", onVisible);
			window.removeEventListener("focus", onVisible);
		};
	}, []);
}

/**
 * Live temperature history sourced from the native rolling buffer: hydrates
 * with the newest samples on mount (the chart keeps 240, so only those are
 * requested), then appends each new sample event. Because the buffer persists
 * in Rust, reopening the app shows history gathered while it was backgrounded.
 */
export function useKilnHistory(): TempSample[] {
	const [history, setHistory] = useState<TempSample[]>([]);
	const hydrate = useRef<() => void>(() => {});

	useEffect(() => {
		if (!isTauri()) return;
		let alive = true;
		let unlisten: (() => void) | undefined;

		hydrate.current = () => {
			getKilnHistory(MAX_SAMPLES)
				.then((points) => {
					if (!alive) return;
					const fetched = points.map((p) => ({
						t: p.t,
						temp: p.temp,
						target: p.target,
					}));
					setHistory((live) => mergeHistory(fetched, live, MAX_SAMPLES));
				})
				.catch(() => {});
		};

		onKilnSample((s) => {
			setHistory((prev) =>
				appendSample(
					prev,
					{ t: s.t, temp: s.temp, target: s.target },
					MAX_SAMPLES,
				),
			);
		})
			.then((fn) => {
				if (alive) unlisten = fn;
				else fn();
			})
			.catch(() => {})
			// Listening before fetching: no gap between snapshot and stream.
			.finally(() => {
				if (alive) hydrate.current();
			});

		return () => {
			alive = false;
			unlisten?.();
		};
	}, []);

	useOnResume(() => hydrate.current());

	return history;
}

/**
 * Native monitor health, updated live. `null` on the web build or before the
 * first reading.
 */
export function useMonitoringStatus(): MonitoringStatus | null {
	const [status, setStatus] = useState<MonitoringStatus | null>(null);
	const refresh = useRef<() => void>(() => {});

	useEffect(() => {
		if (!isTauri()) return;
		let alive = true;
		let unlisten: (() => void) | undefined;
		// Bumped by every event; a fetch that started before one is older than it.
		let eventSeq = 0;

		refresh.current = () => {
			const seq = eventSeq;
			getMonitoringStatus()
				.then((s) => {
					if (alive && seq === eventSeq) setStatus(s);
				})
				.catch(() => {});
		};

		onKilnMonitoring((s) => {
			eventSeq++;
			setStatus(s);
		})
			.then((fn) => {
				if (alive) unlisten = fn;
				else fn();
			})
			.catch(() => {})
			.finally(() => {
				if (alive) refresh.current();
			});

		return () => {
			alive = false;
			unlisten?.();
		};
	}, []);

	useOnResume(() => refresh.current());

	return status;
}
