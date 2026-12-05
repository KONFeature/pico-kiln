// Bridge to the native (Rust) background kiln monitor.
//
// In a Tauri build the Rust supervisor is the single poller of the kiln; the
// frontend reads status/history through these commands + live events instead
// of hitting the Pico directly. On the plain web build `isTauri()` is false and
// none of this is used (see lib/pico/hooks.ts for the source switch).

import { invoke, isTauri as tauriIsTauri } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import {
	isServiceRunning,
	startService,
	stopService,
} from "tauri-plugin-background-service";
import type { KilnStatus } from "@/lib/pico/types";
import { type KilnSnapshot, unwrapSnapshot } from "./snapshot";

/** True when running inside the Tauri shell (desktop or mobile). */
export function isTauri(): boolean {
	try {
		return tauriIsTauri();
	} catch {
		return false;
	}
}

/** A single temperature sample from the native rolling history buffer. */
export interface KilnHistoryPoint {
	/** Epoch milliseconds. */
	t: number;
	temp: number;
	target: number | null;
	state: string;
}

/** Native monitor health (drives the "not monitoring" toast). */
export interface MonitoringStatus {
	/** Poller alive with a pollable URL (false for none, or an https:// one). */
	running: boolean;
	active: boolean;
	reachable: boolean;
	/** Several polls failed in a row: the last reading is no longer live. */
	stale: boolean;
	url?: string | null;
	/** Why polling fails, e.g. the https:// notice when `running` is false. */
	lastError?: string | null;
	lastOk?: number | null;
	lastOkAgeMs?: number | null;
}

// === Commands ===

/** Point the native poller at a kiln (or clear it with `null`). */
export async function setKilnUrl(url: string | null): Promise<void> {
	await invoke("set_kiln_url", { url: url || null });
}

/**
 * Latest status the native monitor holds (null before the first poll). Rejects
 * with `KilnUnreachableError` once the kiln stopped answering, rather than
 * handing back a frozen reading as if it were live.
 */
export async function getKilnStatus(): Promise<KilnStatus | null> {
	return unwrapSnapshot(await invoke<KilnSnapshot | null>("get_kiln_status"));
}

/** Rolling temperature history (last 4h); `limit` = newest N samples only. */
export async function getKilnHistory(
	limit?: number,
): Promise<KilnHistoryPoint[]> {
	return invoke<KilnHistoryPoint[]>("get_kiln_history", { limit });
}

/** Native monitor health snapshot. */
export async function getMonitoringStatus(): Promise<MonitoringStatus> {
	return invoke<MonitoringStatus>("monitoring_status");
}

/** Force an immediate poll (e.g. right after a control command). */
export async function refreshKiln(): Promise<void> {
	await invoke("refresh_kiln");
}

// === Events ===

export function onKilnStatus(
	handler: (status: KilnStatus) => void,
): Promise<UnlistenFn> {
	return listen<KilnStatus>("kiln://status", (e) => handler(e.payload));
}

export function onKilnSample(
	handler: (sample: KilnHistoryPoint) => void,
): Promise<UnlistenFn> {
	return listen<KilnHistoryPoint>("kiln://sample", (e) => handler(e.payload));
}

export function onKilnMonitoring(
	handler: (status: MonitoringStatus) => void,
): Promise<UnlistenFn> {
	return listen<MonitoringStatus>("kiln://monitoring", (e) =>
		handler(e.payload),
	);
}

// === Foreground service (promotion) ===

const ACTIVE_STATES = new Set(["RUNNING", "TUNING"]);

/** Whether a status warrants keeping the foreground service alive. */
export function isActiveStatus(status: KilnStatus | undefined | null): boolean {
	if (!status) return false;
	if (ACTIVE_STATES.has(status.state)) return true;
	return Boolean(status.scheduled_profile);
}

function tempTarget(status: KilnStatus): string {
	const temp = `${Math.round(status.current_temp)}\u00b0C`;
	return status.target_temp && status.target_temp > 0
		? `${temp} \u2192 ${Math.round(status.target_temp)}\u00b0C`
		: temp;
}

function countdown(seconds: number): string {
	if (seconds <= 0) return "moments";
	const h = Math.floor(seconds / 3600);
	const m = Math.floor((seconds % 3600) / 60);
	if (h > 0) return `${h}h ${m}m`;
	if (m > 0) return `${m}m`;
	return "less than a minute";
}

/**
 * Title + body for the foreground-service notification. Kept in sync with
 * `notification_content` in monitor/mod.rs. Returns null for states that don't
 * warrant a notification.
 */
function describeStatus(
	status: KilnStatus,
): { title: string; body: string } | null {
	switch (status.state) {
		case "RUNNING": {
			const title = status.profile_name
				? `Firing: ${status.profile_name}`
				: "Kiln firing";
			let body = tempTarget(status);
			if (
				status.step_index !== undefined &&
				status.total_steps !== undefined &&
				status.total_steps > 0
			) {
				body += ` \u00b7 Step ${status.step_index + 1}/${status.total_steps}`;
			}
			return { title, body };
		}
		case "TUNING":
			return { title: "PID tuning", body: tempTarget(status) };
		default:
			return status.scheduled_profile
				? {
						title: "Firing scheduled",
						body: `Starts in ${countdown(status.scheduled_profile.seconds_until_start)}`,
					}
				: null;
	}
}

/**
 * One-line content text for the foreground-service notification set when the
 * service first starts. Live updates thereafter are pushed natively by the Rust
 * monitor via `update_notification` (works while backgrounded), so no JS-side
 * re-post is needed.
 */
function serviceLabel(status: KilnStatus): string {
	const parts = describeStatus(status);
	if (!parts) return "Monitoring kiln";
	return parts.body ? `${parts.title} \u00b7 ${parts.body}` : parts.title;
}

/**
 * Ensure the foreground service matches the kiln's active state: start it when
 * the kiln becomes active (so monitoring survives the app being backgrounded),
 * and leave shutdown to the Rust service, which self-demotes once the kiln
 * settles. Safe to call on every status update. Start is the only side we drive
 * from JS; the native service owns stopping itself.
 */
export async function syncForegroundService(
	status: KilnStatus | null,
): Promise<void> {
	if (!isTauri()) return;
	if (!isActiveStatus(status)) return;
	try {
		if (await isServiceRunning()) return;
		await startService({
			// biome-ignore lint/style/noNonNullAssertion: isActiveStatus guards null
			serviceLabel: serviceLabel(status!),
			foregroundServiceType: "dataSync",
		});
	} catch {
		// Already running or platform rejected — non-fatal for monitoring.
	}
}

/** Explicitly stop the foreground service (used when clearing the kiln URL). */
export async function stopForegroundService(): Promise<void> {
	if (!isTauri()) return;
	try {
		if (await isServiceRunning()) await stopService();
	} catch {
		// Not running — ignore.
	}
}
