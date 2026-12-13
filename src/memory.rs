#[cfg(target_os = "macos")]
pub fn release_unused_heap_pages() {
    unsafe extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
    }

    // SAFETY: Passing a null zone asks libsystem_malloc to reclaim releasable
    // pages across its zones. This function does not access application data.
    let _ = unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
}

#[cfg(target_os = "linux")]
pub fn release_unused_heap_pages() {
    unsafe extern "C" {
        fn malloc_trim(pad: usize) -> i32;
    }

    // SAFETY: malloc_trim is a glibc allocator hint and only releases free
    // heap pages; it does not invalidate live allocations.
    let _ = unsafe { malloc_trim(0) };
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn release_unused_heap_pages() {}
