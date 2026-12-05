#![no_std]
#![no_main]
use core::mem::MaybeUninit;
use kiln_control::mock::{CountingWatchdog, MockSensor, MockSsr};
use kiln_control::{ControlParams, Controller};
use kiln_core::profile::{Profile, Step};
use kiln_core::protocol::{Command, ProfileName};

type C = Controller<MockSensor, MockSsr, CountingWatchdog>;
static mut CTL: MaybeUninit<C> = MaybeUninit::uninit();

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! { loop {} }

#[allow(static_mut_refs)]
fn ctl() -> &'static mut C { unsafe { CTL.assume_init_mut() } }

#[no_mangle]
#[inline(never)]
#[allow(static_mut_refs)]
pub extern "C" fn bench_init() {
    let c = Controller::new(MockSensor::new(25.0), MockSsr::new(), CountingWatchdog::new(), ControlParams::default(), 0);
    unsafe { CTL.write(c) };
    let c = ctl();
    c.iterate(None, 0, 0);
    let prof = Profile::new(&[Step::ramp(1200.0, Some(100.0), None)]).unwrap();
    c.iterate(Some(Command::RunProfile { profile: ProfileName::new("glaze.json").unwrap(), parsed: prof }), 1000, 1);
}

/// one outer tick; returns 1 if a status was published
#[no_mangle]
#[inline(never)]
pub extern "C" fn bench_tick(now_ms: u32, temp_bits: u32, wall_s: u32) -> u32 {
    let c = ctl();
    c.sensor_mut().set_temp(f32::from_bits(temp_bits));
    let o = c.iterate(None, now_ms as u64, wall_s as i64);
    o.publish.is_some() as u32 + 2 * o.faulted as u32
}

#[no_mangle]
#[inline(never)]
pub extern "C" fn bench_sub(now_ms: u32) -> u32 {
    ctl().ssr_subtick(now_ms as u64).unwrap() as u32
}

#[no_mangle]
#[inline(never)]
pub extern "C" fn bench_snapshot(now_ms: u32) -> u32 {
    ctl().snapshot(now_ms as u64, 1_700_000_000).ssr_output as u32
}
