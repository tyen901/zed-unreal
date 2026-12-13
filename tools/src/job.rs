use anyhow::{Context, Result, ensure};
use std::{
    ffi::{CStr, CString},
    hash::{DefaultHasher, Hash, Hasher},
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    ptr, thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{ERROR_ALREADY_EXISTS, ERROR_CANCELLED, GetLastError},
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectA, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject, TerminateJobObject,
        },
        Threading::GetCurrentProcess,
    },
};

pub const CANCELLED: i32 = ERROR_CANCELLED.cast_signed();

// The descriptor server owns its configure children. Each index process also
// joins a project job so a terminal refresh can supersede that entire subtree.
pub fn own_children() -> Result<()> {
    attach(create(None)?.0)
}

pub fn replace_index(project: &Path) -> Result<()> {
    let mut key = DefaultHasher::new();
    project.to_string_lossy().to_lowercase().hash(&mut key);
    let id = format!("{:016x}", key.finish());
    // Serialize handover for the same project across engine versions and targets.
    let gate = crate::files::data_dir()?
        .join("Index")
        .join(format!("{id}.lock"));
    let _gate = crate::files::lock(&gate)?;
    let name = CString::new(format!("Local\\ZedUnreal.Index.{id}"))?;
    let (mut job, exists) = create(Some(&name))?;
    if exists {
        println!("Stopping the previous index for {}", project.display());
        // SAFETY: this handle names only the previous index of this descriptor.
        if unsafe { TerminateJobObject(job.as_raw_handle(), ERROR_CANCELLED) } == 0 {
            return Err(io::Error::last_os_error()).context("Stopping the previous index");
        }
        let start = Instant::now();
        loop {
            drop(job);
            let (next, busy) = create(Some(&name))?;
            job = next;
            if !busy {
                break;
            }
            ensure!(
                start.elapsed() < Duration::from_secs(10),
                "Previous index is still shutting down"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }
    attach(job)
}

fn create(name: Option<&CStr>) -> Result<(OwnedHandle, bool)> {
    let name = name.map_or(ptr::null(), |s| s.as_ptr().cast());
    // SAFETY: name is null or an ASCII C string held by the caller.
    let raw = unsafe { CreateJobObjectA(ptr::null(), name) };
    if raw.is_null() {
        return Err(io::Error::last_os_error()).context("Creating a Windows job");
    }
    // SAFETY: read the status before any other Windows call. We own the handle.
    let exists = unsafe { GetLastError() == ERROR_ALREADY_EXISTS };
    Ok((unsafe { OwnedHandle::from_raw_handle(raw) }, exists))
}

fn attach(job: OwnedHandle) -> Result<()> {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: the information buffer matches the class, and both handles are live.
    unsafe {
        if SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            ptr::from_ref(&limits).cast(),
            u32::try_from(size_of_val(&limits))?,
        ) == 0
            || AssignProcessToJobObject(job.as_raw_handle(), GetCurrentProcess()) == 0
        {
            return Err(io::Error::last_os_error()).context("Tracking Unreal subprocesses");
        }
    }
    // Windows closes the handle at process exit, including Ctrl+C or a killed
    // terminal. Dropping it earlier would terminate the current process too.
    std::mem::forget(job);
    Ok(())
}
