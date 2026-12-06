use super::omnifs_info::OmniTarget;
use anyhow::{Context, Result, ensure};
use std::io;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION, STARTUPINFOEXW, UpdateProcThreadAttribute,
    WaitForSingleObject,
};

pub(super) fn copy_directory(program: &Path, source: &Path, target: OmniTarget) -> Result<()> {
    let checked_path = |path: &Path| {
        ensure!(
            path.is_absolute() && path.file_name().is_some(),
            "OmniFs 路径必须为完整路径。"
        );
        path.to_str()
            .filter(|path| !path.contains(['\0', '"']))
            .map(str::to_owned)
            .context("OmniFs 路径包含无效字符。")
    };
    let program = checked_path(program)?;
    let source = checked_path(source)?;
    let arguments = format!(
        "\"{program}\" copy \"{source}\" {}",
        target.directory_argument()
    );
    let application = wide(&program);
    let mut arguments = wide(&arguments);

    let job = writer_job()?;
    let handles = [job.as_raw_handle()];
    let attributes = Attributes::for_job(&handles)?;
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.lpAttributeList = attributes.ptr;
    let mut process = PROCESS_INFORMATION::default();
    // SAFETY: The command line is writable and NUL terminated. The job, attribute list and
    // job handle array stay live through process creation. No handles are inherited.
    os_call(unsafe {
        CreateProcessW(
            application.as_ptr(),
            arguments.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT,
            null(),
            null(),
            &startup.StartupInfo,
            &mut process,
        )
    })
    .context("无法在独立 Windows 作业中启动 OmniFs 写入。")?;
    // SAFETY: A successful creation transfers these two handles to this process.
    let (process, _thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(process.hProcess),
            OwnedHandle::from_raw_handle(process.hThread),
        )
    };
    // The job has one active process at most, and closes if the client disappears.
    // SAFETY: The process handle remains owned by this function.
    if unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) } != WAIT_OBJECT_0 {
        return Err(io::Error::last_os_error()).context("等待 OmniFs 写入退出失败。");
    }
    let mut code = 0;
    // SAFETY: The handle is live and code is writable.
    os_call(unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) })
        .context("无法读取 OmniFs 写入退出状态。")?;
    ensure!(code == 0, "OmniFs 写入退出状态为 {code}。");
    Ok(())
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

fn writer_job() -> Result<OwnedHandle> {
    // SAFETY: Both security attributes and name are optional. The resulting job is private.
    let raw = unsafe { CreateJobObjectW(null(), null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error()).context("无法创建 OmniFs 写入作业。");
    }
    // SAFETY: The valid handle returned by CreateJobObjectW is owned here.
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_ACTIVE_PROCESS | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    limits.BasicLimitInformation.ActiveProcessLimit = 1;
    // SAFETY: The structure matches the selected information class and remains live.
    os_call(unsafe {
        SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    })
    .context("无法限制 OmniFs 写入作业。")?;
    Ok(handle)
}

struct Attributes<'a> {
    ptr: LPPROC_THREAD_ATTRIBUTE_LIST,
    _storage: Vec<u64>,
    _job_handles: &'a [std::os::windows::io::RawHandle; 1],
}

impl<'a> Attributes<'a> {
    fn for_job(handles: &'a [std::os::windows::io::RawHandle; 1]) -> Result<Self> {
        let mut bytes = 0;
        // SAFETY: A null list queries the required allocation size.
        unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes) };
        ensure!(bytes != 0, "无法确定 OmniFs 进程属性的大小。");
        let mut storage = vec![0_u64; bytes.div_ceil(size_of::<u64>())];
        let ptr = storage.as_mut_ptr().cast();
        // SAFETY: ptr addresses aligned storage of the size reported by Windows.
        os_call(unsafe { InitializeProcThreadAttributeList(ptr, 1, 0, &mut bytes) })
            .context("无法初始化 OmniFs 进程属性。")?;
        let attributes = Self {
            ptr,
            _storage: storage,
            _job_handles: handles,
        };
        // SAFETY: The attribute list is initialized and the supplied handle array is live.
        os_call(unsafe {
            UpdateProcThreadAttribute(
                attributes.ptr,
                0,
                PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
                handles.as_ptr().cast(),
                size_of::<std::os::windows::io::RawHandle>(),
                null_mut(),
                null(),
            )
        })
        .context("无法将 OmniFs 写入进程绑定到作业。")?;
        Ok(attributes)
    }
}

impl Drop for Attributes<'_> {
    fn drop(&mut self) {
        // SAFETY: The list was initialized and is deleted before freeing its storage.
        unsafe { DeleteProcThreadAttributeList(self.ptr) };
    }
}

fn os_call(success: i32) -> io::Result<()> {
    if success == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
