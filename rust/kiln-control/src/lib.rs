//! `kiln-control` — the Core 1 real-time safety loop for the pico-kiln
//! controller, a platform-generic port of `kiln/control_thread.py`.
//!
//! The crate is split so the fire-relevant logic is provable off-device:
//!
//! - [`Controller`] is a **synchronous** state machine that performs one control
//!   iteration per call ([`Controller::iterate`]) plus the 10 Hz SSR sub-tick
//!   ([`Controller::ssr_subtick`]). It is generic over the [`kiln_hal::platform`]
//!   traits (sensor, SSR, watchdog), takes time injected, and pulls in no
//!   `embassy` dependency — so the exact shipping logic runs under `cargo test`
//!   and in `kiln-sim` against a thermal model.
//!
//! The async task that drives the `Controller` (embassy-time cadence + channel
//! I/O) lives in `kiln-firmware`, which reimplements the loop to weave in the
//! cross-core flash-pause handshake.
#![cfg_attr(not(test), no_std)]

pub mod controller;
pub mod params;

#[cfg(any(test, feature = "mock"))]
pub mod mock;

pub use controller::{Controller, IterationOutcome, ScheduledItem};
pub use params::ControlParams;

#[cfg(test)]
mod tests {
    use super::mock::{CountingWatchdog, MockSensor, MockSsr};
    use super::{ControlParams, Controller};
    use kiln_core::profile::{Profile, Step};
    use kiln_core::protocol::{Command, ProfileName};
    use kiln_core::state::{KilnError, KilnState};
    use kiln_core::tuner::TuningMode;

    fn name(s: &str) -> ProfileName {
        ProfileName::new(s).unwrap()
    }

    fn new_controller() -> Controller<MockSensor, MockSsr, CountingWatchdog> {
        Controller::new(
            MockSensor::new(25.0),
            MockSsr::new(),
            CountingWatchdog::new(),
            ControlParams::default(),
            0,
        )
    }

    #[test]
    fn constructor_arms_watchdog() {
        let c = new_controller();
        assert_eq!(c.watchdog().started_ms, Some(8_000));
        assert_eq!(c.state(), KilnState::Idle);
    }

    #[test]
    fn run_profile_then_pid_commands_heat_below_target() {
        let mut c = new_controller();
        let profile = Profile::new(&[Step::ramp(200.0, Some(100.0), None)]).unwrap();

        // Warm-up idle tick so the loop has read the sensor (current_temp = 25),
        // as the real loop is already reading temperature when a run arrives;
        // run_profile then seeds step_start_temp from 25, not 0.
        c.iterate(None, 500, 0);

        let out = c.iterate(
            Some(Command::RunProfile {
                profile: name("glaze.json"),
                parsed: profile,
            }),
            1_000,
            1,
        );
        assert!(!out.faulted);
        assert_eq!(c.state(), KilnState::Running);

        // Hold the measured temperature at 25 °C while the ramp setpoint climbs;
        // the PID must then command heat and the watchdog must be fed each tick.
        for i in 2..=120u64 {
            let o = c.iterate(None, i * 1_000, i as i64);
            assert!(!o.faulted);
        }

        let snap = c.snapshot(121_000, 121);
        assert_eq!(snap.state, KilnState::Running);
        assert!(
            snap.target_temp > 26.0,
            "ramp target should climb above the 25C start, got {}",
            snap.target_temp
        );
        assert!(
            snap.ssr_output > 0.0,
            "PID should command heat below target, got {}",
            snap.ssr_output
        );
        assert_eq!(snap.profile_name.unwrap().as_str(), "glaze.json");
        // warm-up tick + run tick + 119 loop ticks, each fed once.
        assert_eq!(c.watchdog().feeds, 121);
    }

    #[test]
    fn sustained_sensor_faults_emergency_without_feeding_watchdog() {
        let mut c = new_controller();

        // One good reading initialises the filter (watchdog fed).
        let o = c.iterate(None, 1_000, 1);
        assert!(!o.faulted);
        assert_eq!(c.watchdog().feeds, 1);

        // Now the sensor faults forever. Early faults return last-good (still
        // fed); once the cold-start budget (40) is exhausted the loop must hit
        // the emergency path: SSR forced off, error state, NO watchdog feed.
        c.sensor_mut().set_fault(true);
        let mut faulted = false;
        for i in 2..=80u64 {
            let feeds_before = c.watchdog().feeds;
            let off_before = c.ssr().force_off_count;
            let o = c.iterate(None, i * 1_000, i as i64);
            if o.faulted {
                assert_eq!(
                    c.watchdog().feeds,
                    feeds_before,
                    "watchdog must NOT be fed on the emergency iteration"
                );
                assert!(
                    c.ssr().force_off_count > off_before,
                    "SSR must be forced off on emergency"
                );
                assert_eq!(c.state(), KilnState::Error);
                faulted = true;
                break;
            } else {
                assert_eq!(c.watchdog().feeds, feeds_before + 1);
            }
        }
        assert!(
            faulted,
            "sustained sensor faults must trigger the emergency path"
        );
    }

    #[test]
    fn emergency_publishes_error_status_once_for_logging() {
        let mut c = new_controller();
        // One good reading initialises the filter.
        assert!(!c.iterate(None, 1_000, 1).faulted);

        // Sensor faults forever; the emergency iteration must PUBLISH an Error
        // status so Core 0 can log the terminal ERROR row and clear the recovery
        // pointer. Faulted ticks return before the normal status check, so without
        // the fix they publish nothing and the last logged row stays RUNNING.
        c.sensor_mut().set_fault(true);
        let mut emergency = None;
        for i in 2..=80u64 {
            let o = c.iterate(None, i * 1_000, i as i64);
            if o.faulted {
                emergency = Some(o);
                break;
            }
        }
        let o = emergency.expect("emergency path must be reached");
        let snap = o
            .publish
            .expect("emergency iteration must publish an Error status for logging");
        assert_eq!(snap.state, KilnState::Error);
        assert!(matches!(snap.error, Some(KilnError::SensorFault)));

        // A subsequent faulted tick (already in Error) must NOT republish — avoid
        // waking the logger every second once the terminal row is written.
        let o2 = c.iterate(None, 81_000, 81);
        assert!(o2.faulted);
        assert!(
            o2.publish.is_none(),
            "must not republish while already in Error"
        );
    }

    #[test]
    fn over_temp_in_run_publishes_error_once_off_cycle() {
        // The normal (non-fault) path only checks status_due to publish. A clean
        // Running→Error transition (over-temp) landing inside the 5 s status window
        // must still publish once, or Core 0 never logs the terminal ERROR row /
        // fixes the recovery pointer. `faulted` must stay false (soft-recoverable).
        let mut c = new_controller();
        let profile = Profile::new(&[Step::hold(100.0, 100_000.0)]).unwrap();
        c.iterate(None, 500, 0); // warm-up: first status publish (t=500)
        c.iterate(
            Some(Command::RunProfile {
                profile: name("glaze.json"),
                parsed: profile,
            }),
            1_000,
            1,
        );
        assert_eq!(c.state(), KilnState::Running);

        // 1400 °C is in-range (≤1500) so it is an over-temp, not a sensor fault.
        // With a 3-sample median, the second reading carries the median over 1300.
        c.sensor_mut().set_temp(1400.0);

        // Still within the 5 s window (last publish t=500): a normal tick must not
        // publish — this establishes status_due is false here.
        let pre = c.iterate(None, 1_500, 1);
        assert!(
            pre.publish.is_none(),
            "status_due should be false mid-window"
        );

        // Median now crosses max_temp → Running→Error. Must force a publish despite
        // status_due still being false.
        let o = c.iterate(None, 2_000, 2);
        assert!(
            !o.faulted,
            "over-temp is soft-recoverable: faulted must stay false"
        );
        assert_eq!(c.state(), KilnState::Error);
        let snap = o
            .publish
            .expect("clean→Error transition must publish for logging");
        assert_eq!(snap.state, KilnState::Error);
        assert!(matches!(
            snap.error,
            Some(KilnError::MaxTempExceeded { .. })
        ));

        // Already in Error, still mid-window: must not republish every tick.
        let o2 = c.iterate(None, 2_500, 2);
        assert!(
            o2.publish.is_none(),
            "must not republish while already in Error mid-window"
        );
    }

    #[test]
    fn shutdown_forces_ssr_off_and_returns_to_idle() {
        let mut c = new_controller();
        let profile = Profile::new(&[Step::hold(100.0, 10_000.0)]).unwrap();
        c.iterate(
            Some(Command::RunProfile {
                profile: name("bisque.json"),
                parsed: profile,
            }),
            1_000,
            1,
        );
        assert_eq!(c.state(), KilnState::Running);

        let off_before = c.ssr().force_off_count;
        c.iterate(Some(Command::Shutdown), 2_000, 2);
        assert_eq!(c.state(), KilnState::Idle);
        assert!(
            c.ssr().force_off_count > off_before,
            "Shutdown must force the SSR off"
        );
        assert!(c.snapshot(2_000, 2).profile_name.is_none());
    }

    #[test]
    fn start_tuning_enters_tuning_and_publishes_snapshot() {
        let mut c = new_controller();
        c.iterate(
            Some(Command::StartTuning {
                mode: TuningMode::Safe,
                max_temp: None,
            }),
            1_000,
            1,
        );
        assert_eq!(c.state(), KilnState::Tuning);

        // Next tick runs the tuning path: SAFE step 0 holds 60% SSR.
        c.iterate(None, 2_000, 2);
        let snap = c.snapshot(2_000, 2);
        assert_eq!(snap.state, KilnState::Tuning);
        let t = snap.tuning.expect("tuning snapshot present while tuning");
        assert_eq!(t.mode, TuningMode::Safe);
        assert_eq!(t.total_steps, 3);
        assert_eq!(t.ssr_percent, 60.0);

        // Stop tuning returns to idle and clears the snapshot.
        c.iterate(Some(Command::StopTuning), 3_000, 3);
        assert_eq!(c.state(), KilnState::Idle);
        assert!(c.snapshot(3_000, 3).tuning.is_none());
    }

    #[test]
    fn flash_pause_does_not_zero_duty_until_next_cycle() {
        // Regression: the firmware's flash-write handshake de-energises the SSR
        // before parking Core 1. It used `force_ssr_off`, which zeroes the LOCKED
        // duty — re-latched only at the next SSR cycle boundary — so a flash
        // flush at 100% duty knocked the relay off for the REMAINDER of the 20 s
        // cycle (observed: ~15 s dropout every 120 s flush). `pause_ssr_off` must
        // leave the schedule untouched so the first sub-tick after the park
        // re-energises immediately.
        let mut c = new_controller();
        let profile = Profile::new(&[Step::ramp(1200.0, Some(10_000.0), None)]).unwrap();
        c.iterate(None, 500, 0); // warm-up read (25°C)
        c.iterate(
            Some(Command::RunProfile {
                profile: name("glaze.json"),
                parsed: profile,
            }),
            1_000,
            1,
        );
        // Far below target → PID commands (near) full duty. Advance past a cycle
        // boundary so the duty is locked in and the relay is ON.
        c.iterate(None, 2_000, 2);
        assert!(c.ssr_subtick(21_000).unwrap(), "relay ON at high duty");

        // Flash pause mid-cycle: pins off, schedule untouched.
        c.pause_ssr_off().unwrap();

        // First sub-tick after the park (100 ms later, same cycle) must be ON
        // again — with the old force_ssr_off this stayed OFF until the next
        // cycle boundary (up to SSR_CYCLE_TIME later).
        assert!(
            c.ssr_subtick(21_100).unwrap(),
            "relay must re-energise on the first sub-tick after a flash pause"
        );
    }

    #[test]
    fn completing_a_profile_de_energises_the_relay_immediately() {
        // The SSR duty is latched per cycle; without an explicit force-off the relay
        // keeps its locked duty for the rest of the 20 s cycle after COMPLETE.
        let mut c = new_controller();
        let profile = Profile::new(&[Step::hold(500.0, 30.0)]).unwrap();
        c.iterate(None, 0, 0);
        c.iterate(
            Some(Command::RunProfile {
                profile: name("x.json"),
                parsed: profile,
            }),
            1_000,
            1,
        );
        // Sensor stuck at 25 C under a 500 C hold => PID saturated at 100 %.
        let mut now = 1_000u64;
        let mut completed_at = None;
        for _ in 0..60 {
            now += 1_000;
            c.iterate(None, now, (now / 1000) as i64);
            for s in 0..10u64 {
                let on = c.ssr_subtick(now + s * 100).unwrap();
                if let Some(t) = completed_at {
                    assert!(
                        !on || now + s * 100 <= t,
                        "relay still ON {} ms after COMPLETE",
                        now + s * 100 - t
                    );
                }
            }
            if completed_at.is_none() && c.state() == KilnState::Complete {
                completed_at = Some(now);
            }
        }
        assert!(completed_at.is_some(), "profile must complete");
    }

    #[test]
    fn stop_applied_between_ticks_de_energises_before_the_next_iterate() {
        let mut c = new_controller();
        let profile = Profile::new(&[Step::ramp(1200.0, Some(10_000.0), None)]).unwrap();
        c.iterate(None, 500, 0);
        c.iterate(
            Some(Command::RunProfile {
                profile: name("glaze.json"),
                parsed: profile,
            }),
            1_000,
            1,
        );
        c.iterate(None, 2_000, 2);
        assert!(c.ssr_subtick(21_000).unwrap(), "relay ON at high duty");

        // 300 ms after the last outer tick, 700 ms before the next one.
        let off_before = c.ssr().force_off_count;
        c.apply_command(Command::Stop, 21_300, 21);
        assert_eq!(c.state(), KilnState::Idle);
        assert!(c.ssr().force_off_count > off_before);
        assert!(!c.ssr_subtick(21_400).unwrap(), "relay stays OFF at the next sub-tick");
    }

    #[test]
    fn scheduled_profile_fires_when_due() {
        let mut c = new_controller();
        let profile = Profile::new(&[Step::hold(100.0, 10_000.0)]).unwrap();
        c.iterate(
            Some(Command::ScheduleProfile {
                profile: name("sched.json"),
                parsed: profile,
                start_time: 5_000,
            }),
            1_000,
            1_000,
        );
        assert_eq!(c.state(), KilnState::Idle);

        let snap = c.snapshot(2_000, 4_000);
        let s = snap.scheduled.expect("scheduled snapshot present");
        assert_eq!(s.profile.as_str(), "sched.json");
        assert_eq!(s.seconds_until_start, 1_000);

        // Before the start time the kiln stays idle.
        c.iterate(None, 2_000, 4_000);
        assert_eq!(c.state(), KilnState::Idle);

        // At/after the start time the scheduler hands the profile to the loop.
        c.iterate(None, 3_000, 6_000);
        assert_eq!(c.state(), KilnState::Running);
        assert_eq!(
            c.snapshot(3_000, 6_000).profile_name.unwrap().as_str(),
            "sched.json"
        );
    }

    // ---- blind-heating cap (SA-9) ---------------------------------------

    use crate::controller::BLIND_CUT_MS;

    /// Drive `secs` outer ticks (1 s) with the 10 Hz sub-ticks, starting at `*t`.
    /// Returns (element-on ms, tick index of the first faulted iteration, if any).
    fn drive(
        c: &mut Controller<MockSensor, MockSsr, CountingWatchdog>,
        t: &mut u64,
        secs: u64,
    ) -> (u64, Option<u64>) {
        let mut on_ms = 0;
        for i in 0..secs {
            let o = c.iterate(None, *t, (*t / 1000) as i64);
            if o.faulted {
                return (on_ms, Some(i + 1));
            }
            for k in 1..=10u64 {
                if c.ssr_subtick(*t + k * 100).unwrap() {
                    on_ms += 100;
                }
            }
            *t += 1_000;
        }
        (on_ms, None)
    }

    /// A controller running a ramp far above `raw_c` (so the PID saturates at
    /// 100 %), warmed up for 30 s of good readings.
    fn running_saturated(raw_c: f32) -> (Controller<MockSensor, MockSsr, CountingWatchdog>, u64) {
        let mut c = new_controller();
        c.sensor_mut().set_temp(raw_c);
        let profile = Profile::new(&[Step::ramp(1_200.0, Some(10_000.0), None)]).unwrap();
        c.iterate(None, 500, 0);
        c.iterate(
            Some(Command::RunProfile {
                profile: name("p.json"),
                parsed: profile,
            }),
            1_000,
            1,
        );
        let mut t = 1_000;
        drive(&mut c, &mut t, 30);
        (c, t)
    }

    #[test]
    fn blind_heating_at_full_power_is_cut_after_ten_seconds() {
        // Cold start budget = 40 faults. Before the cap the element stayed on for
        // 30 s of the 39 s blind window (bench/fw-safety/02-loop-main.log).
        let (mut c, mut t) = running_saturated(25.0);
        c.sensor_mut().set_fault(true);
        let (on_ms, faulted_at) = drive(&mut c, &mut t, 60);
        assert!(
            on_ms <= BLIND_CUT_MS,
            "element on {on_ms} ms while blind, cap is {BLIND_CUT_MS} ms"
        );
        assert!(on_ms >= BLIND_CUT_MS - 1_000, "cap must not fire early: {on_ms} ms");
        // The cap is not an error: the 40-fault budget still decides ERROR.
        assert_eq!(faulted_at, Some(40));
        assert_eq!(c.state(), KilnState::Error);
    }

    #[test]
    fn blind_cut_forces_the_pins_off_not_just_the_request() {
        let (mut c, mut t) = running_saturated(25.0);
        c.sensor_mut().set_fault(true);
        let before = c.ssr().force_off_count;
        drive(&mut c, &mut t, 9); // 9 faults: still within the cap
        assert_eq!(c.ssr().force_off_count, before);
        drive(&mut c, &mut t, 2); // 10th fault tick crosses it
        assert!(c.ssr().force_off_count > before);
        assert_eq!(c.snapshot(t, 0).ssr_output, 0.0, "status must show the cut");
        assert_eq!(c.state(), KilnState::Running, "the cap must not raise an error");
    }

    #[test]
    fn single_fault_in_a_noisy_stream_does_not_cut_power() {
        // A fault every 5th tick never builds a streak: output and relay must be
        // identical to the fault-free run, and the relay is never forced off.
        let (mut clean, mut tc) = running_saturated(25.0);
        let (clean_on, _) = drive(&mut clean, &mut tc, 100);

        let (mut noisy, mut tn) = running_saturated(25.0);
        let before = noisy.ssr().force_off_count;
        let mut noisy_on = 0;
        for i in 0..100 {
            noisy.sensor_mut().set_fault(i % 5 == 0);
            noisy_on += drive(&mut noisy, &mut tn, 1).0;
        }
        assert_eq!(noisy.ssr().force_off_count, before);
        assert_eq!(noisy_on, clean_on);
        assert_eq!(noisy.state(), KilnState::Running);
    }

    #[test]
    fn nine_second_dropout_never_cuts_and_recovery_restores_heating() {
        let (mut c, mut t) = running_saturated(25.0);
        let before = c.ssr().force_off_count;
        c.sensor_mut().set_fault(true);
        let (on_ms, faulted) = drive(&mut c, &mut t, 9);
        assert_eq!((on_ms, faulted), (9_000, None));
        assert_eq!(c.ssr().force_off_count, before);

        // Ride through a cut, then a good reading: normal control returns (the
        // duty re-latches at the next SSR cycle boundary, so allow one cycle).
        let (_, _) = drive(&mut c, &mut t, 5); // faults 10..14: cut
        assert!(c.ssr().force_off_count > before);
        c.sensor_mut().set_fault(false);
        let (on_ms, faulted) = drive(&mut c, &mut t, 45);
        assert_eq!(faulted, None);
        assert_eq!(c.state(), KilnState::Running);
        assert!(on_ms >= 15_000, "heating must resume after a good read: {on_ms} ms");
        assert!(c.snapshot(t, 0).ssr_output >= 90.0);
    }

    #[test]
    fn hot_budget_still_escalates_to_error_on_the_twentieth_fault() {
        // Hot (>= 100 C seen): 20 faults to ERROR, unchanged by the cap.
        let (mut c, mut t) = running_saturated(200.0);
        c.sensor_mut().set_fault(true);
        let (on_ms, faulted_at) = drive(&mut c, &mut t, 60);
        assert_eq!(faulted_at, Some(20));
        assert!(on_ms <= BLIND_CUT_MS);
        assert_eq!(c.state(), KilnState::Error);
    }

    #[test]
    fn blind_cap_ignores_moderate_output() {
        // Below the 90 % threshold the rule does not apply: hold at 60 C with the
        // sensor at 59.9 C keeps the PID well under 90 %.
        let mut c = new_controller();
        c.sensor_mut().set_temp(59.0);
        let profile = Profile::new(&[Step::hold(60.0, 3_600.0)]).unwrap();
        c.iterate(None, 500, 0);
        c.iterate(
            Some(Command::RunProfile {
                profile: name("p.json"),
                parsed: profile,
            }),
            1_000,
            1,
        );
        let mut t = 1_000;
        drive(&mut c, &mut t, 30);
        assert!(c.snapshot(t, 0).ssr_output < 90.0);
        let before = c.ssr().force_off_count;
        c.sensor_mut().set_fault(true);
        let (_, faulted) = drive(&mut c, &mut t, 15);
        assert_eq!(faulted, None);
        assert_eq!(c.ssr().force_off_count, before);
    }

    #[test]
    fn blind_heating_is_cut_during_tuning_too() {
        // HIGH_TEMP step 0 drives 100 % open-loop on the (stale) temperature.
        let mut c = new_controller();
        c.iterate(
            Some(Command::StartTuning {
                mode: TuningMode::HighTemp,
                max_temp: None,
            }),
            1_000,
            1,
        );
        let mut t = 2_000;
        drive(&mut c, &mut t, 30);
        assert_eq!(c.state(), KilnState::Tuning);
        c.sensor_mut().set_fault(true);
        let (on_ms, faulted_at) = drive(&mut c, &mut t, 60);
        assert!(on_ms <= BLIND_CUT_MS, "tuner heated blind for {on_ms} ms");
        assert_eq!(faulted_at, Some(40));
        assert_eq!(c.state(), KilnState::Error);
    }
}
