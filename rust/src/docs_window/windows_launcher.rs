use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use anyhow::{Context, Result};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    IDispatch, IServiceProvider,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{
    CSIDL_DESKTOP, IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellWindows,
    SID_STopLevelBrowser, SVGIO_BACKGROUND, SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{BSTR, Interface};

pub(super) fn launch(helper: &Path) -> Result<()> {
    let helper = std::path::absolute(helper).context("无法获取文档窗口程序的绝对路径")?;
    let helper = BSTR::from_wide(&helper.as_os_str().encode_wide().collect::<Vec<_>>());
    // Every COM object below stays on this thread and drops before the apartment.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
        .ok()
        .context("无法初始化 Windows 桌面 Shell")?;
    let _apartment = Apartment;
    let empty = VARIANT::default();
    let desktop = VARIANT::from(CSIDL_DESKTOP as i32);
    let mut desktop_window = 0;

    // Use Explorer's desktop view so the shell launches the asInvoker viewer
    // as the interactive user, including when HotPE ran with other credentials.
    unsafe {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL)
            .context("无法连接 Windows 资源管理器")?;
        let desktop = windows
            .FindWindowSW(
                &desktop,
                &empty,
                SWC_DESKTOP,
                &mut desktop_window,
                SWFO_NEEDDISPATCH,
            )
            .context("未找到当前会话的 Windows 桌面")?;
        let services: IServiceProvider = desktop.cast().context("无法获取桌面 Shell 服务")?;
        let browser: IShellBrowser = services
            .QueryService(&SID_STopLevelBrowser)
            .context("无法获取桌面的 Shell 浏览器")?;
        let view = browser
            .QueryActiveShellView()
            .context("无法获取活动桌面视图")?;
        let view: IDispatch = view
            .GetItemObject(SVGIO_BACKGROUND)
            .context("无法获取桌面自动化对象")?;
        let view: IShellFolderViewDual = view.cast().context("无法查询桌面文件夹视图")?;
        let shell: IShellDispatch2 = view
            .Application()
            .and_then(|application| application.cast())
            .context("无法获取桌面的 ShellExecute 服务")?;
        let unspecified = VARIANT::from("");
        shell
            .ShellExecute(
                &helper,
                &unspecified,
                &unspecified,
                &VARIANT::from("open"),
                &VARIANT::from(SW_SHOWNORMAL.0),
            )
            .context("无法启动 HotPE 文档窗口")
    }
}

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        // A successful CoInitializeEx on this thread owns one matching release.
        unsafe { CoUninitialize() }
    }
}
