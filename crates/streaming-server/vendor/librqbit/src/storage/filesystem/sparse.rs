//! RILLIO (vendor/README-RILLIO.md, Change 5; upstream bd62a3213ddc
//! "windows: set files as sparse"): FSCTL_SET_SPARSE on an open file.

#[cfg(windows)]
pub(crate) fn mark_file_sparse(f: &std::fs::File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;
    use windows_sys::Win32::System::IO::DeviceIoControl;

    let mut returned = 0u32;
    // SAFETY: a valid open handle owned by `f` for the duration of the call;
    // no input or output buffer, a local for the byte count, no OVERLAPPED
    // (the handle is synchronous).
    let ok = unsafe {
        DeviceIoControl(
            f.as_raw_handle() as _,
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}
