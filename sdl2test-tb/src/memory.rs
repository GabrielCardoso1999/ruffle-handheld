use std::time::{Duration, Instant};

/// Return unused allocator pages between frames rather than on the audio thread.
pub struct MemoryMaintenance {
    last_check: Instant,
    profile: bool,
}

impl MemoryMaintenance {
    pub fn new(profile: bool) -> Self {
        Self { last_check: Instant::now(), profile }
    }

    pub fn poll(&mut self) {
        if self.last_check.elapsed() < Duration::from_secs(10) {
            return;
        }
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        {
            // The device's older glibc provides mallinfo, but not mallinfo2.
            let info = unsafe { libc::mallinfo() };
            let started = Instant::now();
            let released = if info.fordblks >= 16 * 1024 * 1024 {
                // Leave headroom for subsequent small allocations.
                unsafe { libc::malloc_trim(8 * 1024 * 1024) != 0 }
            } else {
                false
            };
            if self.profile {
                eprintln!(
                    "HEAPPROFILE used_MiB={:.3} free_MiB={:.3} trim_ms={:.3} released={}",
                    (info.uordblks as i64 + info.hblkhd as i64) as f64 / 1048576.0,
                    info.fordblks as f64 / 1048576.0,
                    started.elapsed().as_secs_f64() * 1000.0,
                    released,
                );
            }
        }
        self.last_check = Instant::now();
    }
}
