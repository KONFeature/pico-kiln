import { useEffect, useState } from "react";
import type { KilnStatus } from "@/lib/pico/types";

export interface TempSample {
	t: number;
	temp: number;
	target: number | null;
}

/**
 * Accumulates a rolling, in-memory window of temperature readings keyed by the
 * query's `updatedAt` so each successful poll appends at most one sample. Lives
 * only while mounted (no persistence) — it's a live glance, not a log.
 */
export function useTemperatureHistory(
	status: KilnStatus | undefined,
	updatedAt: number | undefined,
	max = 120,
): TempSample[] {
	const [history, setHistory] = useState<TempSample[]>([]);

	useEffect(() => {
		if (!status || updatedAt === undefined) return;
		setHistory((prev) => {
			const last = prev[prev.length - 1];
			if (last && last.t === updatedAt) return prev;
			const next = [
				...prev,
				{
					t: updatedAt,
					temp: status.current_temp,
					// 0 = idle / natural cooling (SSR off), not a real setpoint to plot.
					target:
						status.target_temp && status.target_temp > 0
							? status.target_temp
							: null,
				},
			];
			return next.length > max ? next.slice(next.length - max) : next;
		});
	}, [status, updatedAt, max]);

	return history;
}
