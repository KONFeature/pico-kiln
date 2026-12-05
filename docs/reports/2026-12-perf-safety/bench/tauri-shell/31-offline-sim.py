# Offline-poll simulation of Monitor supervisor loop (mod.rs spawn_supervisor):
# loop { poll_once; sleep(next_delay) }, kiln unreachable for 1 h.
def backoff(base, f, cap=60):
    if f == 0: return base
    return min(base * (2 ** min(f, 10)), max(cap, base))
def sim(base, attempt_cost, new, hours=1.0):
    t = 0; n = 0; f = 0; busy = 0
    while t < 3600 * hours:
        n += 1; t += attempt_cost; busy += attempt_cost; f += 1
        t += backoff(base, f) if new else base
    return n / hours, busy / hours
print("state  failure-mode        before polls/h (radio-busy s/h)   after polls/h (radio-busy s/h)")
for name, base in [("TUNING 2s", 2), ("RUNNING 5s", 5), ("ERROR 15s", 15), ("IDLE 30s", 30)]:
    for mode, old_cost, new_cost in [("refused/no-route(~0s)", 0.0, 0.0), ("blackhole timeout", 10.0, 3.0)]:
        b = sim(base, old_cost, False); a = sim(base, new_cost, True)
        print(f"{name:11s} {mode:22s} {b[0]:6.0f} ({b[1]:5.0f})              {a[0]:6.0f} ({a[1]:5.0f})")
