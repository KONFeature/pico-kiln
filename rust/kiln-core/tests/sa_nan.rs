//! SA (safety audit): NaN / non-finite propagation through the PID clamp and the
//! over-temperature cutoff. Each test states the SAFE behaviour; a failure is a gap.
use kiln_core::pid::Pid;
use kiln_core::state::{ControllerConfig, KilnController, KilnState};

fn pid() -> Pid {
    Pid::new(25.0, 0.14, 160.0, 0.0, 100.0)
}

#[test]
fn sa_pid_nan_setpoint_must_not_command_full_power() {
    let mut p = pid();
    let out = p.update(f32::NAN, 25.0, 1_000);
    assert!(out.is_finite() && out <= 0.0, "NaN setpoint -> output {out} (want 0)");
}

#[test]
fn sa_pid_nan_measurement_must_not_command_full_power() {
    let mut p = pid();
    let out = p.update(100.0, f32::NAN, 1_000);
    assert!(out.is_finite() && out <= 0.0, "NaN measurement -> output {out} (want 0)");
}

#[test]
fn sa_pid_inf_gain_times_zero_error_is_nan_full_power() {
    // kp = +inf (e.g. config "PID_KP_BASE": 1e999) with error exactly 0.
    let mut p = Pid::new(f32::INFINITY, 0.0, 0.0, 0.0, 100.0);
    let out = p.update(100.0, 100.0, 1_000);
    assert!(out.is_finite() && out <= 0.0, "inf*0 -> output {out} (want 0)");
}

#[test]
fn sa_nan_max_temp_must_not_disable_cutoff() {
    let cfg = ControllerConfig { max_temp: f32::NAN, ..ControllerConfig::default() };
    let mut k = KilnController::new(cfg);
    k.update(1450.0, 1_000);
    assert_eq!(k.state, KilnState::Error, "NaN MAX_TEMP: 1450 C did not trip the cutoff");
}

#[test]
fn sa_neg_inf_filtered_temp_blind_heat() {
    // THERMOCOUPLE_OFFSET = -1e999 makes every reading -inf: cutoff can never trip
    // and the PID sees an infinite error.
    use kiln_core::temp_filter::TempFilter;
    let mut f = TempFilter::<8>::new(f32::NEG_INFINITY, 3);
    let t = f.push_reading(100.0);
    assert!(t.is_err() || t.unwrap().is_finite(), "filter returned {:?}", t);
}
