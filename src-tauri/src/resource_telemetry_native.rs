//! Native host counters for Windows and macOS. No subprocesses or extra dependencies.
use super::{HostSample, Metric};

struct Counters {
    cpu_total: Option<u64>,
    cpu_ticks: Option<(u64, u64)>,
    memory_total: Option<u64>,
    memory_available: Option<u64>,
}

pub(super) fn update(sample: &mut HostSample, previous: Option<(u64, u64)>) -> Option<(u64, u64)> {
    let native = platform::collect();
    let metric = |value: Option<u64>, source: &str, reason: &str| {
        value.map_or_else(
            || Metric::missing(source, reason),
            |value| Metric::known(value, source),
        )
    };
    if let Some(total) = native.cpu_total {
        sample.cpu_total = Metric::known(total, platform::CPU_CAPACITY);
    }
    sample.cpu_available = metric(
        cpu_estimate(sample.cpu_total.value, previous, native.cpu_ticks),
        platform::CPU_SOURCE,
        platform::CPU_UNAVAILABLE,
    );
    sample.memory_total = metric(
        native.memory_total,
        platform::MEMORY_TOTAL_SOURCE,
        "physical memory capacity unavailable",
    );
    sample.memory_available = metric(
        native.memory_available,
        platform::MEMORY_AVAILABLE_SOURCE,
        "available physical memory unavailable",
    );
    native.cpu_ticks
}

fn cpu_estimate(
    capacity: Option<u64>,
    previous: Option<(u64, u64)>,
    current: Option<(u64, u64)>,
) -> Option<u64> {
    let (previous_total, previous_idle) = previous?;
    let (total, idle) = current?;
    let total = total.checked_sub(previous_total)?;
    let idle = idle.checked_sub(previous_idle)?;
    if total == 0 || idle > total {
        return None;
    }
    u64::try_from(u128::from(capacity?) * u128::from(idle) / u128::from(total)).ok()
}

#[cfg(target_os = "macos")]
mod platform {
    use super::Counters;
    use std::mem::{size_of, MaybeUninit};
    use std::ptr;

    pub const CPU_CAPACITY: &str = "macOS sysctl hw.logicalcpu";
    pub const CPU_SOURCE: &str = "macOS Mach host CPU interval estimate";
    pub const CPU_UNAVAILABLE: &str = "need two recent valid Mach counter samples";
    pub const MEMORY_TOTAL_SOURCE: &str = "macOS sysctl hw.memsize";
    pub const MEMORY_AVAILABLE_SOURCE: &str = "macOS Mach free and file-backed memory estimate";

    unsafe extern "C" {
        fn mach_port_deallocate(
            task: libc::mach_port_t,
            name: libc::mach_port_t,
        ) -> libc::kern_return_t;
    }

    struct Host(libc::mach_port_t);

    impl Drop for Host {
        fn drop(&mut self) {
            // mach_host_self returned a send right owned by this task.
            unsafe { mach_port_deallocate(libc::mach_task_self(), self.0) };
        }
    }

    pub fn collect() -> Counters {
        let cpu_total = sysctl::<u32>(c"hw.logicalcpu")
            .filter(|count| *count > 0)
            .map(|count| u64::from(count) * 1000);
        let memory_total = sysctl::<u64>(c"hw.memsize").filter(|total| *total > 0);
        // The native call returns a host-port right used only for these two samples.
        let port = unsafe { libc::mach_host_self() };
        let (cpu_ticks, memory_available) = if port == 0 {
            (None, None)
        } else {
            let host = Host(port);
            (
                cpu_ticks(&host),
                memory_total.and_then(|total| available(&host, total)),
            )
        };
        Counters {
            cpu_total,
            cpu_ticks,
            memory_total,
            memory_available,
        }
    }

    fn sysctl<T>(key: &std::ffi::CStr) -> Option<T> {
        let mut result = MaybeUninit::<T>::uninit();
        let mut length = size_of::<T>();
        // The caller supplies the scalar type of these fixed native sysctls.
        let status = unsafe {
            libc::sysctlbyname(
                key.as_ptr(),
                result.as_mut_ptr().cast(),
                &mut length,
                ptr::null_mut(),
                0,
            )
        };
        if status != 0 || length != size_of::<T>() {
            return None;
        }
        // Successful exact-size output initializes the requested scalar.
        Some(unsafe { result.assume_init() })
    }

    fn cpu_ticks(host: &Host) -> Option<(u64, u64)> {
        let mut ticks = [0u32; 4];
        let mut count = ticks.len() as u32;
        // HOST_CPU_LOAD_INFO provides exactly four natural_t tick counters.
        let status = unsafe {
            libc::host_statistics(
                host.0,
                libc::HOST_CPU_LOAD_INFO,
                ticks.as_mut_ptr().cast(),
                &mut count,
            )
        };
        if status != 0 || count != ticks.len() as u32 {
            return None;
        }
        Some((
            ticks.into_iter().map(u64::from).sum(),
            u64::from(ticks[libc::CPU_STATE_IDLE as usize]),
        ))
    }

    fn available(host: &Host, memory_total: u64) -> Option<u64> {
        let mut stats = MaybeUninit::<libc::vm_statistics64>::zeroed();
        let mut count = libc::HOST_VM_INFO64_COUNT;
        // The structure and count are the Darwin ABI exposed by libc.
        let status = unsafe {
            libc::host_statistics64(
                host.0,
                libc::HOST_VM_INFO64,
                stats.as_mut_ptr().cast(),
                &mut count,
            )
        };
        if status != 0 || count < libc::HOST_VM_INFO64_COUNT {
            return None;
        }
        // Darwin returned the complete initialized structure.
        let stats = unsafe { stats.assume_init() };
        // Darwin already includes speculative pages in free_count. Under
        // pressure file-backed pages approximate additional reclaimable RAM.
        let pages = u64::from(stats.free_count) + u64::from(stats.external_page_count);
        // The selector returns the byte size of a VM page for this host.
        let size = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
        pages
            .checked_mul(size)
            .filter(|available| size > 0 && *available <= memory_total)
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use super::Counters;
    use std::mem::{size_of, MaybeUninit};

    pub const CPU_CAPACITY: &str = "Windows active logical processors";
    pub const CPU_SOURCE: &str = "Windows GetSystemTimes interval estimate";
    pub const CPU_UNAVAILABLE: &str = "need two recent valid samples on one active processor group";
    pub const MEMORY_TOTAL_SOURCE: &str = "Windows GlobalMemoryStatusEx physical capacity";
    pub const MEMORY_AVAILABLE_SOURCE: &str =
        "Windows GlobalMemoryStatusEx available physical memory";

    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    impl FileTime {
        fn ticks(&self) -> u64 {
            u64::from(self.high) << 32 | u64::from(self.low)
        }
    }

    #[repr(C)]
    struct MemoryStatus {
        length: u32,
        load: u32,
        total_phys: u64,
        available_phys: u64,
        total_pagefile: u64,
        available_pagefile: u64,
        total_virtual: u64,
        available_virtual: u64,
        available_extended_virtual: u64,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetSystemTimes(idle: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
        fn GetActiveProcessorCount(group: u16) -> u32;
        fn GetActiveProcessorGroupCount() -> u16;
        fn GlobalMemoryStatusEx(status: *mut MemoryStatus) -> i32;
    }

    pub fn collect() -> Counters {
        // ALL_PROCESSOR_GROUPS gives host capacity. GetSystemTimes only covers
        // the caller's primary group on multi-group hosts.
        let (processors, groups) = unsafe {
            (
                GetActiveProcessorCount(u16::MAX),
                GetActiveProcessorGroupCount(),
            )
        };
        let cpu_total = (processors > 0).then_some(u64::from(processors) * 1000);
        let cpu_ticks = (groups == 1).then(cpu_ticks).flatten();
        let (memory_total, memory_available) = physical_memory();
        Counters {
            cpu_total,
            cpu_ticks,
            memory_total,
            memory_available,
        }
    }

    fn cpu_ticks() -> Option<(u64, u64)> {
        let mut idle = FileTime::default();
        let mut kernel = FileTime::default();
        let mut user = FileTime::default();
        // The pointers refer to three separate ABI-compatible output buffers.
        let status = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
        if status == 0 || idle.ticks() > kernel.ticks() {
            return None;
        }
        // Kernel time already includes idle time.
        Some((kernel.ticks().checked_add(user.ticks())?, idle.ticks()))
    }

    fn physical_memory() -> (Option<u64>, Option<u64>) {
        let mut status = MaybeUninit::<MemoryStatus>::zeroed();
        let status_ptr = status.as_mut_ptr();
        // Windows requires the structure size in the first field before calling.
        let ok = unsafe {
            std::ptr::addr_of_mut!((*status_ptr).length).write(size_of::<MemoryStatus>() as u32);
            GlobalMemoryStatusEx(status_ptr)
        };
        if ok == 0 {
            return (None, None);
        }
        // Successful GlobalMemoryStatusEx initializes the output structure.
        let status = unsafe { status.assume_init() };
        let total = (status.total_phys > 0).then_some(status.total_phys);
        let available = total
            .filter(|total| status.available_phys <= *total)
            .map(|_| status.available_phys);
        (total, available)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimate_uses_idle_delta_and_rejects_reset_or_missing_counters() {
        assert_eq!(
            cpu_estimate(Some(8000), Some((100, 25)), Some((300, 125))),
            Some(4000)
        );
        assert_eq!(
            cpu_estimate(Some(8000), Some((100, 25)), Some((80, 20))),
            None
        );
        assert_eq!(cpu_estimate(Some(8000), None, Some((300, 125))), None);
        assert_eq!(
            cpu_estimate(Some(8000), Some((100, 25)), Some((300, 25))),
            Some(0)
        );
    }
}
