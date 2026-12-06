use ::windows::Win32::Foundation::{HWND as ComWindow, RECT as ComRect};
use ::windows::core::{BOOL, HRESULT, Interface, PCWSTR, PWSTR, w};
use anyhow::{Context, Result, bail, ensure};
use std::cell::RefCell;
use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC, COREWEBVIEW2_RELEASE_CHANNELS_STABLE,
    ICoreWebView2Controller, ICoreWebView2EnvironmentOptions,
    ICoreWebView2NewWindowRequestedEventArgs,
};
use webview2_com::{
    CoTaskMemPWSTR, CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, NewWindowRequestedEventHandler,
};
use windows_sys::Win32::Foundation::{FreeLibrary, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
    LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GWLP_USERDATA, GetClientRect, GetMessageW, GetWindowLongPtrW, IDC_ARROW, IsWindow, KillTimer,
    LoadCursorW, MSG, PostMessageW, PostQuitMessage, RegisterClassW, SW_SHOW, SWP_NOACTIVATE,
    SWP_NOZORDER, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, WM_APP,
    WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_MOVE, WM_NCCREATE, WM_NCDESTROY, WM_SIZE, WM_TIMER,
    WNDCLASSW, WS_OVERLAPPEDWINDOW,
};

type EnvironmentFn =
    unsafe extern "system" fn(*const u16, *const u16, *mut c_void, *mut c_void) -> HRESULT;
type ControllerSlot = RefCell<Option<ICoreWebView2Controller>>;

const STARTUP_MILLISECONDS: u32 = 12_000;
const STARTUP_TIMER: usize = 1;

pub(super) fn show(url: &str) -> Result<()> {
    ensure!(!url.contains('\0'), "文档地址无效。");
    let init = load_environment_function()?;
    let _apartment = Apartment::enter()?;
    let profile = tempfile::Builder::new()
        .prefix("HotPE-docs-")
        .tempdir()
        .context("无法准备文档窗口的临时目录。")?;
    let window = ViewWindow::new()?;
    let window_handle = window.handle;
    let profile_path = wide_path(profile.path());
    let timer = StartupTimer::new(window_handle)?;

    let options = CoreWebView2EnvironmentOptions::default();
    // SAFETY: Only this STA thread can access the options before they are passed to WebView2.
    unsafe { options.set_release_channels(COREWEBVIEW2_RELEASE_CHANNELS_STABLE) };
    let options: ICoreWebView2EnvironmentOptions = options.into();
    let (environment_ready, environment) = channel();
    let handler =
        CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |status, value| {
            let result = status
                .context("系统 WebView2 运行时不可用。")
                .and_then(|()| value.context("系统 WebView2 没有返回环境。"));
            let _ = environment_ready.send(result);
            wake(window_handle);
            Ok(())
        }));
    // SAFETY: The data-directory buffer and COM interfaces remain valid during the call.
    // A null browser folder selects a locally installed runtime.
    unsafe {
        init(
            std::ptr::null(),
            profile_path.as_ptr(),
            options.as_raw(),
            handler.as_raw(),
        )
        .ok()
    }
    .context("无法初始化系统 WebView2。")?;
    let environment = timer.wait(environment)?;

    let (controller_ready, controller) = channel();
    let handler =
        CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |status, value| {
            let result = status
                .context("无法创建系统 WebView2 控件。")
                .and_then(|()| value.context("系统 WebView2 没有返回控制器。"));
            let _ = controller_ready.send(result);
            wake(window_handle);
            Ok(())
        }));
    // SAFETY: The parent HWND is live in this STA and the handler implements the required interface.
    unsafe { environment.CreateCoreWebView2Controller(ComWindow(window_handle), &handler) }
        .context("无法创建系统 WebView2 控件。")?;
    let controller = timer.wait(controller)?;
    *window.controller.borrow_mut() = Some(controller.clone());
    drop(timer);
    let url: Vec<u16> = url.encode_utf16().chain([0]).collect();
    set_bounds(&controller, window_handle)?;
    // SAFETY: The WebView2 objects belong to this STA and the URL buffer is NUL-terminated.
    unsafe {
        let webview = controller.CoreWebView2()?;
        let settings = webview.Settings()?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetIsWebMessageEnabled(false)?;
        settings.SetAreDevToolsEnabled(false)?;
        let mut new_window_token = 0;
        let new_window =
            NewWindowRequestedEventHandler::create(Box::new(|_, args| handle_new_window(args)));
        webview.add_NewWindowRequested(&new_window, &mut new_window_token)?;
        webview.Navigate(PCWSTR(url.as_ptr()))?;
        controller.SetIsVisible(true)?;
        ShowWindow(window_handle, SW_SHOW);
        let _ = controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
    }
    while let Some(message) = next_message()? {
        dispatch(&message);
    }
    Ok(())
}

fn handle_new_window(
    args: Option<ICoreWebView2NewWindowRequestedEventArgs>,
) -> ::windows::core::Result<()> {
    let Some(args) = args else {
        return Ok(());
    };
    let mut user_initiated = BOOL::default();
    // SAFETY: The event args belong to this STA. Mark the event handled before inspecting it
    // because WebView2 otherwise creates its own popup when no replacement window is supplied.
    unsafe {
        args.SetHandled(true)?;
        args.IsUserInitiated(&mut user_initiated)?;
    }
    if !user_initiated.as_bool() {
        return Ok(());
    }

    let mut uri = PWSTR::null();
    // SAFETY: On success, the URI is a NUL-terminated COM allocation. Keep ownership even if
    // the getter fails, in case it returned an allocated pointer.
    let result = unsafe { args.Uri(&mut uri) };
    let _uri_buffer = CoTaskMemPWSTR::from(uri);
    result?;
    if uri.is_null() {
        return Ok(());
    }
    // SAFETY: The URI pointer remains valid until the COM allocation is released.
    if let Ok(url) = unsafe { uri.to_string() } {
        let _ = std::thread::Builder::new()
            .name("HotPE Docs browser".into())
            .spawn(move || {
                let _ = super::fallback::open_browser(&url);
            });
    }
    Ok(())
}

fn load_environment_function() -> Result<EnvironmentFn> {
    let loader = std::env::current_exe()?.with_file_name("WebView2Loader.dll");
    let path = wide_path(&loader);
    // SAFETY: The path is absolute and NUL-terminated. Dependency searches are restricted
    // to the loader's directory and System32.
    let module = unsafe {
        LoadLibraryExW(
            path.as_ptr(),
            null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        return Err(io::Error::last_os_error()).context("无法加载 WebView2Loader.dll。");
    }
    // SAFETY: The module is live and the export name is a NUL-terminated C string.
    let function = unsafe {
        GetProcAddress(
            module,
            c"CreateCoreWebView2EnvironmentWithOptions".as_ptr().cast(),
        )
    };
    let Some(function) = function else {
        let error = io::Error::last_os_error();
        // SAFETY: This releases the sole reference acquired above before any async use.
        unsafe { FreeLibrary(module) };
        return Err(error).context("WebView2Loader.dll 缺少环境入口。");
    };
    // SAFETY: This is the official loader export's ABI. The dedicated helper lets the OS release
    // the module at process exit, including after an initialization timeout with pending callbacks.
    Ok(unsafe {
        std::mem::transmute::<unsafe extern "system" fn() -> isize, EnvironmentFn>(function)
    })
}

fn wide_path(path: &std::path::Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

struct Apartment;

impl Apartment {
    fn enter() -> Result<Self> {
        // SAFETY: This helper initializes COM on its own UI thread with reserved pointer null.
        HRESULT(unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) })
            .ok()
            .context("无法初始化文档窗口的 COM 线程。")?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: This pairs with the successful initialization on the same thread.
        unsafe { CoUninitialize() }
    }
}

struct ViewWindow {
    handle: HWND,
    controller: Rc<ControllerSlot>,
}

impl ViewWindow {
    fn new() -> Result<Self> {
        let class = w!("HotPE.Docs.WebView2");
        let mut window = Self {
            handle: null_mut(),
            controller: Rc::new(RefCell::new(None)),
        };
        // SAFETY: These calls use the helper's module and static class/title strings. The shared
        // controller slot is pinned at a stable address until after its HWND has been destroyed.
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            if instance.is_null() {
                return Err(io::Error::last_os_error()).context("无法定位文档窗口所属程序。");
            }
            let attributes = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                lpszClassName: class.0,
                hInstance: instance,
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                ..Default::default()
            };
            if RegisterClassW(&attributes) == 0 {
                return Err(io::Error::last_os_error()).context("无法注册文档窗口。");
            }
            window.handle = CreateWindowExW(
                0,
                class.0,
                w!("HotPE 文档").0,
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                1000,
                720,
                null_mut(),
                null_mut(),
                instance,
                Rc::as_ptr(&window.controller).cast(),
            );
            if window.handle.is_null() {
                return Err(io::Error::last_os_error()).context("无法创建文档窗口。");
            }
        }
        Ok(window)
    }
}

impl Drop for ViewWindow {
    fn drop(&mut self) {
        close_controller(&self.controller);
        // SAFETY: A live window handle belongs to this UI thread; the controller slot is still live.
        unsafe {
            if IsWindow(self.handle) != 0 {
                DestroyWindow(self.handle);
            }
        }
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Win32 supplies the CREATESTRUCT and DPI rectangle for these messages. The window's
    // user data points to ViewWindow's heap allocation until WM_NCDESTROY.
    unsafe {
        if message == WM_NCCREATE {
            let creation = &*(lparam as *const CREATESTRUCTW);
            SetWindowLongPtrW(window, GWLP_USERDATA, creation.lpCreateParams as _);
        }
        let slot = (GetWindowLongPtrW(window, GWLP_USERDATA) as *const ControllerSlot).as_ref();
        match message {
            WM_SIZE | WM_MOVE => {
                let controller = slot
                    .and_then(|slot| slot.try_borrow().ok())
                    .and_then(|slot| slot.clone());
                if let Some(controller) = controller {
                    if message == WM_SIZE {
                        let _ = set_bounds(&controller, window);
                    } else {
                        let _ = controller.NotifyParentWindowPositionChanged();
                    }
                }
            }
            WM_DPICHANGED => {
                let bounds = &*(lparam as *const RECT);
                SetWindowPos(
                    window,
                    null_mut(),
                    bounds.left,
                    bounds.top,
                    bounds.right - bounds.left,
                    bounds.bottom - bounds.top,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                );
                return 0;
            }
            WM_CLOSE => {
                if let Some(slot) = slot {
                    close_controller(slot);
                }
                DestroyWindow(window);
                return 0;
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                return 0;
            }
            WM_NCDESTROY => {
                SetWindowLongPtrW(window, GWLP_USERDATA, 0);
            }
            _ => {}
        }
        DefWindowProcW(window, message, wparam, lparam)
    }
}

fn close_controller(slot: &ControllerSlot) {
    let controller = slot.try_borrow_mut().ok().and_then(|mut slot| slot.take());
    if let Some(controller) = controller {
        // SAFETY: The controller is closed on the same STA that created it.
        let _ = unsafe { controller.Close() };
    }
}

fn set_bounds(controller: &ICoreWebView2Controller, window: HWND) -> Result<()> {
    let mut bounds = RECT::default();
    // SAFETY: `bounds` points to writable storage and the parent is a live HWND.
    if unsafe { GetClientRect(window, &mut bounds) } == 0 {
        return Err(io::Error::last_os_error()).context("无法读取文档窗口尺寸。");
    }
    // SAFETY: The dimensions come from the controller's parent in the same STA.
    unsafe {
        controller.SetBounds(ComRect {
            left: bounds.left,
            top: bounds.top,
            right: bounds.right,
            bottom: bounds.bottom,
        })
    }?;
    Ok(())
}

struct StartupTimer {
    window: HWND,
    deadline: Instant,
}

impl StartupTimer {
    fn new(window: HWND) -> Result<Self> {
        // SAFETY: The timer is tied to a live window and reports via WM_TIMER.
        if unsafe { SetTimer(window, STARTUP_TIMER, STARTUP_MILLISECONDS, None) } == 0 {
            return Err(io::Error::last_os_error()).context("无法为系统 WebView2 建立启动计时器。");
        }
        Ok(Self {
            window,
            deadline: Instant::now() + Duration::from_millis(u64::from(STARTUP_MILLISECONDS)),
        })
    }

    fn wait<T>(&self, ready: Receiver<Result<T>>) -> Result<T> {
        loop {
            ensure!(Instant::now() < self.deadline, "系统 WebView2 启动超时。");
            match ready.try_recv() {
                Ok(result) => return result,
                Err(TryRecvError::Disconnected) => bail!("系统 WebView2 启动已中断。"),
                Err(TryRecvError::Empty) => {}
            }
            let message = next_message()?.context("文档窗口在启动期间关闭。")?;
            if message.hwnd == self.window
                && message.message == WM_TIMER
                && message.wParam == STARTUP_TIMER
            {
                bail!("系统 WebView2 启动超时。");
            }
            dispatch(&message);
        }
    }
}

impl Drop for StartupTimer {
    fn drop(&mut self) {
        // SAFETY: The ID is only used for our window. Destruction also cancels its timers.
        unsafe { KillTimer(self.window, STARTUP_TIMER) };
    }
}

fn next_message() -> Result<Option<MSG>> {
    let mut message = MSG::default();
    // SAFETY: Storage is writable; a null HWND reads the whole STA message queue.
    match unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } {
        -1 => Err(io::Error::last_os_error()).context("无法读取文档窗口消息。"),
        0 => Ok(None),
        _ => Ok(Some(message)),
    }
}

fn dispatch(message: &MSG) {
    // SAFETY: This message was retrieved from the current UI thread by GetMessageW.
    unsafe {
        TranslateMessage(message);
        DispatchMessageW(message);
    }
}

fn wake(window: HWND) {
    // SAFETY: A private message wakes GetMessageW if COM completed while it was blocked.
    // Posting to a closed window fails harmlessly.
    unsafe { PostMessageW(window, WM_APP, 0, 0) };
}
