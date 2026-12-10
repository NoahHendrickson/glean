//! The shared clock: QPC in 100 ns units. Windows.Graphics.Capture frame
//! times and WASAPI buffer timestamps use the same clock.

use std::sync::OnceLock;

use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

use crate::media::HNS_PER_SECOND;

pub fn now_hns() -> i64 {
    static FREQ: OnceLock<i64> = OnceLock::new();
    let freq = *FREQ.get_or_init(|| {
        let mut f = 0i64;
        unsafe {
            let _ = QueryPerformanceFrequency(&mut f);
        }
        f.max(1)
    });
    let mut c = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
    }
    (c as i128 * HNS_PER_SECOND as i128 / freq as i128) as i64
}
