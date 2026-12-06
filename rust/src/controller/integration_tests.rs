use std::time::{Duration, Instant};
use std::{cell::RefCell, collections::BTreeMap, fs, os::unix::fs::PermissionsExt, rc::Rc};

use slint::ComponentHandle;

use super::*;

#[test]
fn module_search_keeps_results_when_the_input_changes_without_enter() -> Result<()> {
    use slint::Model;

    i_slint_backend_testing::init_no_event_loop();
    let temp = tempfile::tempdir()?;
    let mut state = Controller::new(temp.path().into(), true)?;
    let window = AppWindow::new()?;
    state.start(&window);

    state.action(&window, "navigate", PAGE_HPM);
    state.action(&window, "query-changed", "Genius");
    assert_eq!(window.get_selected_category(), "0");
    assert_eq!(window.get_categories().row_count(), 3);

    state.action(&window, "search", "Genius");
    assert_eq!(window.get_selected_category(), "search");
    assert_eq!(window.get_items().row_count(), 1);
    assert_eq!(window.get_items().row_data(0).unwrap().title, "DiskGenius");

    state.action(&window, "query-changed", "Zip");
    state.sync_rows(&window);
    assert_eq!(window.get_items().row_data(0).unwrap().title, "DiskGenius");
    state.action(&window, "search", "Zip");
    assert_eq!(window.get_items().row_count(), 1);
    assert_eq!(window.get_items().row_data(0).unwrap().title, "7-Zip");

    state.action(&window, "query-changed", "");
    state.action(&window, "search", "");
    assert_eq!(window.get_selected_category(), "search");
    assert_eq!(window.get_items().row_data(0).unwrap().title, "7-Zip");

    state.action(&window, "navigate", PAGE_HOME);
    state.action(&window, "navigate", PAGE_HPM);
    assert_eq!(window.get_selected_category(), "0");
    assert_eq!(window.get_categories().row_count(), 3);
    assert_eq!(window.get_items().row_count(), 2);
    Ok(())
}

#[test]
fn module_category_keyboard_focus_survives_catalog_refresh() -> Result<()> {
    use slint::platform::{Key, WindowEvent};
    use slint::{PhysicalSize, SharedString};

    i_slint_backend_testing::init_no_event_loop();
    let temp = tempfile::tempdir()?;
    let state = Rc::new(RefCell::new(Controller::new(temp.path().into(), true)?));
    let window = AppWindow::new()?;
    window.window().set_size(PhysicalSize::new(900, 640));
    state.borrow_mut().start(&window);
    state.borrow_mut().action(&window, "navigate", PAGE_HPM);

    let handle = window.as_weak();
    let controller = Rc::clone(&state);
    window.on_action(move |action, value| {
        if let Some(window) = handle.upgrade() {
            controller.borrow_mut().action(&window, &action, &value);
        }
    });
    window.show()?;

    let press = |text: SharedString| {
        window
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    };
    let categories = window.get_categories();
    click(window.window(), 220.0, 71.0);
    assert_eq!(window.get_selected_category(), "0");

    press(Key::Tab.into());
    press(" ".into());
    assert_eq!(window.get_selected_category(), "0");
    state.borrow_mut().sync_rows(&window);
    assert_eq!(window.get_categories(), categories);

    press(Key::Return.into());
    assert_eq!(window.get_selected_category(), "1");
    assert_eq!(window.get_categories(), categories);
    press(Key::Tab.into());
    press(Key::Return.into());
    assert_eq!(window.get_selected_category(), "2");
    press(Key::Backtab.into());
    press(Key::Return.into());
    assert_eq!(window.get_selected_category(), "1");
    Ok(())
}

#[test]
fn titlebar_search_keeps_legacy_enter_modifiers() -> Result<()> {
    use slint::platform::{Key, WindowEvent};

    i_slint_backend_testing::init_no_event_loop();
    let window = AppWindow::new()?;
    window.window().set_size(slint::PhysicalSize::new(900, 640));
    window.set_query("disk tool".into());
    let searches = Rc::new(RefCell::new(Vec::new()));
    let captured = Rc::clone(&searches);
    window.on_action(move |action, term| {
        if action == "search" {
            captured.borrow_mut().push(term.to_string());
        }
    });
    window.show()?;
    click(window.window(), 420.0, 20.0);

    let press = |key: Key| {
        window
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
    };
    let release = |key: Key| {
        window
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
    };
    for modifier in [Key::Control, Key::Alt, Key::Meta] {
        press(modifier);
        press(Key::Return);
        release(Key::Return);
        release(modifier);
        assert!(searches.borrow().is_empty());
    }
    press(Key::Return);
    release(Key::Return);
    press(Key::Shift);
    press(Key::Return);
    release(Key::Return);
    release(Key::Shift);
    assert_eq!(*searches.borrow(), ["disk tool", "disk tool"]);
    Ok(())
}

#[test]
fn startup_keeps_home_hidden_until_its_initial_online_check_finishes() -> Result<()> {
    use std::io::{self, BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};

    i_slint_backend_testing::init_no_event_loop();
    let temporary = tempfile::tempdir()?;
    let paths = LocalPaths::new(temporary.path().to_owned());
    paths.ensure_directories()?;

    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let mut config = Config::default();
    config.settings.api_base = format!("http://{}/", listener.local_addr()?);
    config.save(&paths.config)?;
    let mark = paths.root.join("update.mark");
    fs::write(&mark, [])?;

    let respond = |mut socket: TcpStream, body: &str| -> io::Result<()> {
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    };
    let (release_update, wait_for_release) = mpsc::channel();
    let server = std::thread::spawn(move || -> Result<()> {
        let mut replies = BTreeMap::from([
            (
                "/API/HotPE/GetNotices/",
                r#"{"data":{"client":{"content":"公告","type":"info"}}}"#,
            ),
            (
                "/API/HotPE/GetHPMList/",
                r#"{"state":"success","data":[{"class":"常用工具","list":[]}]}"#,
            ),
        ]);
        let mut update_socket = None;
        let deadline = Instant::now() + Duration::from_secs(5);
        for _ in 0..3 {
            let socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        ensure!(Instant::now() < deadline, "启动 API 请求未到达");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => return Err(error.into()),
                }
            };
            socket.set_nonblocking(false)?;
            socket.set_read_timeout(Some(Duration::from_secs(2)))?;
            let mut request = String::new();
            {
                let mut reader = BufReader::new(&socket);
                reader.read_line(&mut request)?;
                let mut header = String::new();
                while reader.read_line(&mut header)? > 0 && header != "\r\n" {
                    header.clear();
                }
            }
            let path = request
                .split_ascii_whitespace()
                .nth(1)
                .context("缺少 API 路径")?;
            if path == "/API/HotPE/GetUpdate/" {
                ensure!(update_socket.replace(socket).is_none(), "重复检查更新");
            } else {
                respond(socket, replies.remove(path).context("请求重复或路径错误")?)?;
            }
        }
        assert!(replies.is_empty());
        wait_for_release.recv_timeout(Duration::from_secs(5))?;
        respond(
            update_socket.context("未收到更新请求")?,
            r#"{"data":{"pe":{"id":"260123","fileName":"HotPE.260123.ISO"}}}"#,
        )?;
        Ok(())
    });

    let state = RefCell::new(Controller::new(paths.root, false)?);
    let window = AppWindow::new()?;
    state.borrow_mut().start(&window);
    assert_eq!(window.get_startup_text().as_str(), "检查环境");
    wait_until(
        &state,
        &window,
        "等待本地扫描和部分 API 响应",
        |state, window| {
            window.get_startup_text().as_str() == "检查更新"
                && !state.catalog.is_empty()
                && window.get_notice().as_str() == "公告"
        },
    )?;
    assert!(window.get_loading());
    assert!(state.borrow().updates.is_none());
    assert!(mark.is_file());
    assert!(window.get_notification_title().is_empty());

    release_update.send(())?;
    wait_until(
        &state,
        &window,
        "等待更新响应后进入首页",
        |_, window| !window.get_loading(),
    )?;
    assert_eq!(window.get_home_state().as_str(), "noDown");
    assert!(!mark.exists());
    assert_eq!(window.get_notification_title().as_str(), "更新完成");
    assert_eq!(window.get_notification_duration(), 30);
    let controller = state.borrow();
    let release = controller
        .updates
        .as_ref()
        .and_then(|updates| updates.pe.as_ref());
    assert_eq!(release.map(|release| release.id.as_str()), Some("260123"));
    server.join().expect("启动 API 测试服务")?;
    Ok(())
}

#[test]
fn offline_start_keeps_the_local_image_and_routes_the_documentation_request() -> Result<()> {
    i_slint_backend_testing::init_no_event_loop();
    let temporary = tempfile::tempdir()?;
    let paths = LocalPaths::new(temporary.path().to_owned());
    paths.ensure_directories()?;
    let image = paths.pe_cache.join("HotPE.230807.ISO");
    let image_bytes = fixture_iso();
    fs::write(&image, &image_bytes)?;

    let mut config = Config::default();
    // TCP port zero cannot be bound as a listening port.
    config.settings.api_base = "http://127.0.0.1:0/".into();
    config.save(&paths.config)?;

    let mut controller = Controller::new(paths.root, false)?;
    controller.open_docs = || anyhow::bail!("系统文档打开测试");
    let state = RefCell::new(controller);
    let window = AppWindow::new()?;
    state.borrow_mut().start(&window);
    wait_until(&state, &window, "等待离线启动完成", |_, window| {
        !window.get_loading()
    })?;

    assert!(!window.get_locked());
    assert_eq!(window.get_active_page().as_str(), "Home");
    assert_eq!(window.get_home_state().as_str(), "noSetup");
    assert_eq!(window.get_notification_title().as_str(), "在线服务暂不可用");
    assert_eq!(state.borrow().images[0].path, image);
    assert_eq!(fs::read(image)?, image_bytes);

    state.borrow_mut().action(&window, "navigate", "Docs");
    assert_eq!(window.get_active_page().as_str(), "Home");
    wait_until(&state, &window, "等待文档启动结果", |_, window| {
        window.get_notification_title() == "无法打开文档"
    })?;
    assert_eq!(window.get_notification_text().as_str(), "系统文档打开测试");
    Ok(())
}

#[test]
fn client_update_accepts_an_alias_of_its_portable_directory() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path().join("HotPE 便携目录");
    let alias = temporary.path().join("客户端入口");
    fs::create_dir(&root)?;
    fs::write(root.join("HotPE_Client.exe"), b"fixture")?;
    std::os::unix::fs::symlink(&root, &alias)?;

    let canonical_root = root.canonicalize()?;
    let executable = alias.join("HotPE_Client.exe");
    assert_ne!(executable.parent(), Some(canonical_root.as_path()));
    validate_client_update_root(&executable, &canonical_root)?;
    assert!(validate_client_update_root(&executable, temporary.path()).is_err());
    Ok(())
}

#[test]
fn downloaded_client_update_shows_deployment_until_preparation_finishes() -> Result<()> {
    i_slint_backend_testing::init_no_event_loop();
    let temporary = tempfile::tempdir()?;
    let mut controller = Controller::new(temporary.path().to_owned(), false)?;
    let window = AppWindow::new()?;
    controller.begin(&window, "下载")?;
    window.set_progress(62.0);

    controller.event(&window, Event::UpdatePreparing);
    assert!(window.get_locked());
    assert_eq!(window.get_progress(), 100.0);
    assert_eq!(
        window.get_status_text().as_str(),
        "正在部署更新，请等待软件重启"
    );

    controller.event(
        &window,
        Event::UpdatePrepared(Err(anyhow::anyhow!("测试解包失败"))),
    );
    assert!(!window.get_locked());
    assert_eq!(window.get_progress(), -1.0);
    assert!(window.get_status_text().is_empty());
    assert_eq!(window.get_notification_title().as_str(), "客户端更新失败");
    assert_eq!(window.get_notification_text().as_str(), "测试解包失败");
    Ok(())
}

#[test]
fn iso_export_results_keep_legacy_visibility_and_release_navigation() -> Result<()> {
    i_slint_backend_testing::init_no_event_loop();
    let temporary = tempfile::tempdir()?;
    let mut controller = Controller::new(temporary.path().to_owned(), false)?;
    let window = AppWindow::new()?;
    let output = temporary.path().join("HotPE 测试镜像.iso");

    controller.begin(&window, "生成镜像")?;
    window.set_flow_step(0);
    assert!(window.get_locked());
    controller.event(&window, Event::IsoExported(Ok(output.clone())));

    assert!(!window.get_locked());
    assert_eq!(window.get_flow_step(), -1);
    assert_eq!(window.get_notification_kind().as_str(), "success");
    assert_eq!(window.get_notification_title().as_str(), "镜像生成成功！");
    assert_eq!(
        window.get_notification_text().as_str(),
        format!("已保存到:{}", output.display())
    );
    assert_eq!(window.get_notification_duration(), 10);

    controller.begin(&window, "生成镜像")?;
    controller.event(
        &window,
        Event::IsoExported(Err(anyhow::anyhow!("测试写入失败"))),
    );

    assert!(!window.get_locked());
    assert_eq!(window.get_notification_kind().as_str(), "error");
    assert_eq!(window.get_notification_title().as_str(), "镜像生成失败！");
    assert!(window.get_notification_text().contains("测试写入失败"));
    assert!(
        window
            .get_notification_text()
            .contains("请前往官网下载或重试。")
    );
    assert_eq!(window.get_notification_duration(), 10);
    Ok(())
}

#[test]
fn notification_blocks_pointer_hits_on_the_titlebar_until_dismissed() -> Result<()> {
    use slint::platform::WindowEvent;

    i_slint_backend_testing::init_no_event_loop();
    let window = AppWindow::new()?;
    window.window().set_size(slint::PhysicalSize::new(900, 640));
    window.set_active_page("MakeISO".into());
    window.set_notification_title("镜像生成成功！".into());
    window.set_notification_text("已保存镜像".into());
    window.set_notification_kind("success".into());
    window.set_notification_duration(0);
    let closes = Rc::new(std::cell::Cell::new(0));
    let count = Rc::clone(&closes);
    let weak = window.as_weak();
    window.on_action(move |action, _| {
        if let Some(window) = weak.upgrade() {
            match action.as_str() {
                "close" => count.set(count.get() + 1),
                "dismiss-notification" => {
                    window.set_notification_title("".into());
                    window.set_notification_text("".into());
                }
                _ => {}
            }
        }
    });
    window.show()?;
    i_slint_backend_testing::mock_elapsed_time(Duration::from_secs(20));

    let type_letter = |text: &str| {
        window
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.into() });
        window
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text: text.into() });
    };
    click(window.window(), 864.0, 25.0);
    assert_eq!(closes.get(), 0);
    assert!(!window.get_notification_title().is_empty());
    click(window.window(), 558.0, 23.0);
    type_letter("x");
    assert!(window.get_query().is_empty());

    click(window.window(), 420.0, 20.0);
    type_letter("a");
    assert_eq!(window.get_query().as_str(), "a");
    click(window.window(), 558.0, 23.0);
    type_letter("x");
    assert_eq!(window.get_query().as_str(), "a");

    click(window.window(), 420.0, 20.0);
    click(window.window(), 860.0, 40.0);
    type_letter("x");
    assert_eq!(window.get_query().as_str(), "a");
    assert!(window.get_notification_title().is_empty());
    assert_eq!(closes.get(), 0);
    click(window.window(), 864.0, 25.0);
    assert_eq!(closes.get(), 1);
    Ok(())
}

#[test]
fn notification_restarts_the_full_timeout_after_pointer_leaves() -> Result<()> {
    use slint::platform::WindowEvent;
    use slint::{LogicalPosition, PhysicalSize};

    i_slint_backend_testing::init_no_event_loop();
    let temp = tempfile::tempdir()?;
    let state = Rc::new(RefCell::new(Controller::new(temp.path().into(), true)?));
    let window = AppWindow::new()?;
    window.window().set_size(PhysicalSize::new(900, 640));
    let callback_state = Rc::clone(&state);
    let weak = window.as_weak();
    window.on_action(move |action, value| {
        if let Some(window) = weak.upgrade() {
            callback_state.borrow_mut().action(&window, &action, &value);
        }
    });
    window.show()?;

    let advance = i_slint_backend_testing::mock_elapsed_time;
    let show_notice = || {
        state
            .borrow_mut()
            .notify_for(&window, "success", "镜像生成成功！", "已保存镜像", 10);
        advance(Duration::ZERO);
    };
    let move_pointer = |x, y| {
        window.window().dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(x, y),
        });
        advance(Duration::ZERO);
    };
    let assert_visible = || assert!(!window.get_notification_title().is_empty());

    show_notice();
    advance(Duration::from_secs(3));
    move_pointer(740.0, 60.0);
    advance(Duration::from_secs(11));
    assert_visible();
    move_pointer(860.0, 40.0);
    advance(Duration::from_secs(11));
    assert_visible();

    move_pointer(465.0, 180.0);
    advance(Duration::from_secs(9));
    assert_visible();
    advance(Duration::from_secs(1));
    assert!(window.get_notification_title().is_empty());

    show_notice();
    let first = window.get_notifications().row_data(0).unwrap().id;
    advance(Duration::from_secs(6));
    show_notice();
    let stacked = window.get_notifications();
    let second = stacked.row_data(0).unwrap().id;
    assert_ne!(first, second);
    assert_eq!(stacked.row_data(1).unwrap().id, first);
    advance(Duration::from_secs(4));
    assert_eq!(stacked.row_count(), 1);
    assert_eq!(stacked.row_data(0).unwrap().id, second);
    window.invoke_action("dismiss-notification".into(), first);
    assert_visible();
    advance(Duration::from_secs(6));
    assert!(window.get_notification_title().is_empty());

    show_notice();
    let first = stacked.row_data(0).unwrap().id;
    show_notice();
    click(window.window(), 860.0, 40.0);
    assert_eq!(stacked.row_count(), 1);
    assert_eq!(stacked.row_data(0).unwrap().id, first);
    assert_visible();
    Ok(())
}

#[test]
fn dismissed_legacy_notice_stays_hidden_until_its_content_changes() -> Result<()> {
    i_slint_backend_testing::init_no_event_loop();
    let temporary = tempfile::tempdir()?;
    let root = temporary.path();
    let paths = LocalPaths::new(root.to_owned());
    paths.ensure_directories()?;
    fs::write(
        &paths.config,
        r#"{"notice":{"content":"旧公告","type":"info","show":false,"future":"keep"}}"#,
    )?;

    let notice = |content: &str, kind: &str| {
        Event::Notice(Ok(Notice {
            content: content.to_owned(),
            kind: kind.to_owned(),
        }))
    };
    let window = AppWindow::new()?;
    let mut controller = Controller::new(root.to_owned(), false)?;
    controller.event(&window, notice("旧公告", "info"));
    assert!(window.get_notice().is_empty());

    controller.event(&window, notice("新公告", "warning"));
    assert_eq!(window.get_notice().as_str(), "新公告");
    assert_eq!(window.get_notice_kind().as_str(), "warning");
    assert!(controller.close(&window));

    let cached_window = AppWindow::new()?;
    let mut cached = Controller::new(root.to_owned(), true)?;
    cached.start(&cached_window);
    assert_eq!(cached_window.get_notice().as_str(), "新公告");
    assert_eq!(cached_window.get_notice_kind().as_str(), "warning");

    controller.action(&window, "dismiss-notice", "");
    assert!(window.get_notice().is_empty());
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(&paths.config)?)?;
    assert_eq!(saved["notice"]["show"].as_bool(), Some(false));
    assert_eq!(saved["notice"]["future"].as_str(), Some("keep"));

    let reopened_window = AppWindow::new()?;
    let mut reopened = Controller::new(root.to_owned(), true)?;
    reopened.start(&reopened_window);
    assert!(reopened_window.get_notice().is_empty());
    reopened.event(&reopened_window, notice("新公告", "info"));
    assert!(reopened_window.get_notice().is_empty());
    reopened.event(&reopened_window, notice("下一则公告", "info"));
    assert_eq!(reopened_window.get_notice().as_str(), "下一则公告");
    Ok(())
}

#[test]
fn pe_download_updates_native_window_and_verified_iso_cache() -> Result<()> {
    use std::io::{self, BufRead, BufReader, Write};
    use std::net::TcpListener;

    i_slint_backend_testing::init_no_event_loop();
    let temporary = tempfile::tempdir()?;
    let state = Rc::new(RefCell::new(Controller::new(
        temporary.path().to_owned(),
        false,
    )?));
    let paths = state.borrow().paths.clone();
    fs::create_dir_all(&paths.tools)?;

    let iso = fixture_iso();
    let file_name = "HotPE.260123.ISO";
    let cache_path = paths.pe_cache.join(file_name);
    fs::write(paths.tools.join("source.iso"), &iso)?;
    let aria2 = paths.tools.join("aria2c.exe");
    fs::write(
        &aria2,
        r#"#!/bin/sh
set -eu
for argument in "$@"; do
    case "$argument" in
        --dir=*) directory=${argument#--dir=} ;;
        --out=*) output=${argument#--out=} ;;
    esac
done
tools=${0%/*}
printf '[#123 16KiB/48KiB(33%%) CN:1 DL:16KiB ETA:2s]\r'
attempts=0
while [ ! -f "$tools/finish-fixture" ]; do
    [ -d "$tools" ] && [ "$attempts" -lt 400 ] || exit 2
    attempts=$((attempts + 1))
    sleep 0.02
done
cp "$tools/source.iso" "$directory/$output"
"#,
    )?;
    fs::set_permissions(&aria2, fs::Permissions::from_mode(0o700))?;

    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    state.borrow_mut().config.settings.api_base = format!("http://{}/", listener.local_addr()?);
    let (refresh_started, wait_for_refresh) = mpsc::channel();
    let (finish_refresh, wait_for_response) = mpsc::channel();
    let server = std::thread::spawn(move || -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    ensure!(Instant::now() < deadline, "镜像完成后没有检查更新");
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => return Err(error.into()),
            }
        };
        socket.set_nonblocking(false)?;
        socket.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut reader = BufReader::new(&socket);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        assert_eq!(
            line.split_ascii_whitespace().nth(1),
            Some("/API/HotPE/GetUpdate/")
        );
        loop {
            line.clear();
            if reader.read_line(&mut line)? == 0 || line == "\r\n" {
                break;
            }
        }
        refresh_started.send(())?;
        wait_for_response.recv_timeout(Duration::from_secs(5))?;
        let body = r#"{"data":{"pe":{"id":"260123","fileName":"HotPE.260123.ISO","name":"重新获取的版本信息"}}}"#;
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )?;
        Ok(())
    });

    let window = AppWindow::new()?;
    let weak_window = window.as_weak();
    let callback_state = Rc::clone(&state);
    window.on_action(move |action, value| {
        if let Some(window) = weak_window.upgrade() {
            callback_state.borrow_mut().action(&window, &action, &value);
        }
    });
    // Supply the same event that receives online metadata, without starting live requests.
    state.borrow_mut().event(
        &window,
        Event::Updates(
            Ok(Box::new(Updates {
                pe: Some(Release {
                    id: "260123".into(),
                    size: Some(iso.len() as u64),
                    file_name: file_name.into(),
                    download_url: format!("http://127.0.0.1:1/{file_name}"),
                    ..Release::default()
                }),
                client: None,
            })),
            false,
        ),
    );
    assert_eq!(window.get_home_state().as_str(), "noDown");

    window.invoke_action("download-pe".into(), "".into());
    assert!(window.get_locked());
    assert_eq!(window.get_progress(), 0.0);
    assert_eq!(window.get_status_text().as_str(), "请求中...");

    wait_until(&state, &window, "接收下载进度", |_, window| {
        window.get_progress() == 33.0
    })?;
    assert!(window.get_locked());
    assert!(window.get_status_text().contains("16KiB/s"));
    assert!(!cache_path.exists());
    fs::write(paths.tools.join("finish-fixture"), [])?;

    wait_until(
        &state,
        &window,
        "等待镜像完成后检查更新",
        |_, _| wait_for_refresh.try_recv().is_ok(),
    )?;
    assert!(cache_path.is_file());
    assert!(window.get_locked());
    assert_eq!(window.get_home_state().as_str(), "noDown");
    finish_refresh.send(())?;

    wait_until(
        &state,
        &window,
        "验证并重新扫描镜像",
        |state, _| !state.images.is_empty(),
    )?;
    assert!(!window.get_locked());
    assert_eq!(window.get_progress(), -1.0);
    assert_eq!(window.get_home_state().as_str(), "noSetup");
    assert_eq!(window.get_notification_title().as_str(), "下载完成");
    let images = &state.borrow().images;
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].release_id, 260123);
    assert_eq!(images[0].path, cache_path);
    assert_eq!(fs::read(cache_path)?, iso);
    assert_eq!(fs::read_dir(&paths.pe_cache)?.count(), 1);
    let installed = state.borrow();
    let metadata = installed
        .updates
        .as_ref()
        .and_then(|updates| updates.pe.as_ref());
    assert_eq!(
        metadata.map(|release| release.name.as_str()),
        Some("重新获取的版本信息")
    );
    server.join().expect("下载后检查更新的 API 测试服务")?;
    Ok(())
}

#[test]
fn hpm_download_cancel_and_retry_keep_the_original_target() -> Result<()> {
    hpm_download_cancel_and_retry_on_targets(false)
}

#[test]
fn hpm_downloads_remain_bound_when_installations_reorder() -> Result<()> {
    hpm_download_cancel_and_retry_on_targets(true)
}

fn hpm_download_cancel_and_retry_on_targets(shared_disk: bool) -> Result<()> {
    use slint::Model;

    const MODULE: &str = "夹具模块_测试作者_1.2_示例.HPM";
    const PAYLOAD: &[u8] = b"HotPE-HPM sample";

    i_slint_backend_testing::init_no_event_loop();
    let temporary = tempfile::tempdir()?;
    let mut controller = Controller::new(temporary.path().to_owned(), false)?;
    controller.probe_storage = hpm_fixture_inventory;
    let paths = controller.paths.clone();
    let state = Rc::new(RefCell::new(controller));
    if shared_disk {
        fs::write(paths.root.join("shared-disk"), [])?;
    }
    for id in ["media-a", "media-b"] {
        let root = paths.root.join(id);
        fs::create_dir_all(root.join("HotPE"))?;
        fs::create_dir_all(root.join("HotProgMods"))?;
        local::write_pe_install(&root, "UDisk", 260123)?;
    }
    let module_a = paths.root.join("media-a/HotProgMods").join(MODULE);
    let module_b = paths.root.join("media-b/HotProgMods").join(MODULE);
    let legacy_marker = module_b.with_extension("HPM.aria2");
    fs::write(&legacy_marker, b"legacy piece map without data")?;

    fs::create_dir_all(&paths.tools)?;
    fs::write(paths.tools.join("module-payload"), PAYLOAD)?;
    let aria2 = paths.tools.join("aria2c.exe");
    fs::write(
        &aria2,
        r#"#!/bin/sh
set -eu
for argument in "$@"; do
    case "$argument" in
        --dir=*) directory=${argument#--dir=} ;;
        --out=*) output=${argument#--out=} ;;
    esac
done
tools=${0%/*}
partial="$directory/$output"
if [ -f "$partial" ] && [ -f "$partial.aria2" ]; then
    printf '%s' 'resumed' > "$tools/$output.resumed"
else
    printf '%s' 'HotP' > "$partial"
    printf '%s' 'new piece map' > "$partial.aria2"
fi
printf '[#123 4B/16B(25%%) CN:1 DL:4B ETA:3s]\r'
attempts=0
while [ ! -f "$tools/$output.finish" ]; do
    if [ -f "$tools/$output.fail" ]; then
        printf '%s\n' 'fixture transfer stopped' >&2
        exit 1
    fi
    [ -d "$tools" ] && [ "$attempts" -lt 400 ] || exit 2
    attempts=$((attempts + 1))
    sleep 0.02
done
cp "$tools/module-payload" "$partial"
rm -f "$partial.aria2"
"#,
    )?;
    fs::set_permissions(&aria2, fs::Permissions::from_mode(0o700))?;

    let inventory = hpm_fixture_inventory(&paths)?;
    let key_a = module_key(&inventory.installations[0], MODULE);
    let key_b = module_key(&inventory.installations[1], MODULE);
    let partial_a = module_cache_destination(&paths, &key_a).with_extension("hpm.part");
    let complete_b = module_cache_destination(&paths, &key_b);
    let partial_b = complete_b.with_extension("hpm.part");
    let signal_for = |partial: &Path, suffix: &str| -> PathBuf {
        paths.tools.join(format!(
            "{}.{suffix}",
            partial.file_name().unwrap().to_string_lossy()
        ))
    };
    let signal_a = |suffix| signal_for(&partial_a, suffix);
    let signal_b = |suffix| signal_for(&partial_b, suffix);

    let window = AppWindow::new()?;
    window.window().set_size(slint::PhysicalSize::new(900, 640));
    let weak_window = window.as_weak();
    let callback_state = Rc::clone(&state);
    window.on_action(move |action, value| {
        if let Some(window) = weak_window.upgrade() {
            callback_state.borrow_mut().action(&window, &action, &value);
        }
    });
    state.borrow_mut().event(
        &window,
        Event::Catalog(Ok(vec![HpmCategory {
            name: "测试分类".into(),
            modules: vec![HpmModule {
                file_name: MODULE.into(),
                name: "夹具模块".into(),
                maker: "测试作者".into(),
                version: "1.2".into(),
                description: "示例".into(),
                modified: String::new(),
                size: Some(PAYLOAD.len() as u64),
                download_url: "http://127.0.0.1:1/fixture.hpm".into(),
            }],
        }])),
    );
    state.borrow_mut().refresh(&window);
    wait_until(&state, &window, "识别两块测试盘", |_, window| {
        window.get_pe_drives().row_count() == 2
    })?;
    let choose_pe = |id: &str| {
        let root = paths.root.join(id).display().to_string();
        let choice = window
            .get_pe_drives()
            .iter()
            .find(|volume| volume.label.as_str() == root)
            .unwrap();
        window.invoke_action("select-pe-drive".into(), choice.id);
    };
    choose_pe("media-a");
    window.invoke_action("navigate".into(), "HPMDl".into());
    window.show()?;

    click(window.window(), 853.0, 75.0);
    wait_until(&state, &window, "启动甲盘模块传输", |_, window| {
        window
            .get_items()
            .row_data(0)
            .is_some_and(|row| row.progress == 25.0)
    })?;
    assert_eq!(window.get_task_count(), 1);
    assert!(!module_a.exists());

    if shared_disk {
        fs::write(paths.root.join("reverse-partitions"), [])?;
        state.borrow_mut().refresh(&window);
        wait_until(
            &state,
            &window,
            "重新枚举同盘的两个 PE 安装",
            |state, _| !state.probing,
        )?;
        assert_eq!(
            window.get_items().row_data(0).unwrap().progress,
            25.0,
            "首个安装的枚举 ID 变化不应丢失其任务进度"
        );
    }
    choose_pe("media-b");
    assert_eq!(
        window.get_items().row_data(0).unwrap().action.as_str(),
        "下载"
    );
    click(window.window(), 853.0, 75.0);
    window.invoke_action("navigate".into(), "TaskMgr".into());
    wait_until(
        &state,
        &window,
        "两块盘独立传输同名模块",
        |_, window| {
            let rows = window.get_items();
            rows.row_count() == 2 && rows.iter().all(|row| row.progress == 25.0)
        },
    )?;
    assert!(legacy_marker.is_file() && !signal_b("resumed").exists());
    let task_order = || {
        window
            .get_items()
            .iter()
            .map(|row| row.id.to_string())
            .collect::<Vec<_>>()
    };
    let dismiss_notice = || {
        if !window.get_notification_title().is_empty() {
            click(window.window(), 860.0, 40.0);
            assert!(window.get_notification_title().is_empty());
        }
    };
    assert_eq!(task_order(), [key_a.clone(), key_b.clone()]);
    assert!(
        window
            .get_items()
            .iter()
            .all(|row| { row.status == "下载中：25%(4B/s)|剩余时间:3s | 4B/16B" })
    );

    fs::write(signal_a("fail"), [])?;
    wait_until(&state, &window, "甲盘失败后可重试", |_, window| {
        window.get_items().row_data(0).unwrap().action == "重试"
    })?;
    fs::remove_file(signal_a("fail"))?;
    dismiss_notice();
    click(window.window(), 773.0, 83.0);
    wait_until(
        &state,
        &window,
        "重试的甲盘任务移到队列末尾",
        |_, window| {
            let items = window.get_items();
            items.row_count() == 2 && items.iter().all(|row| row.progress == 25.0)
        },
    )?;
    assert_eq!(task_order(), [key_b.clone(), key_a.clone()]);

    click(window.window(), 833.0, 157.0);
    wait_until(
        &state,
        &window,
        "取消甲盘任务并清理其进度",
        |_, window| window.get_task_count() == 1,
    )?;
    assert_eq!(window.get_items().row_data(0).unwrap().id, key_b);
    assert!(!partial_a.exists());
    assert!(!partial_a.with_extension("part.aria2").exists());
    assert!(partial_b.exists());

    fs::write(signal_b("fail"), [])?;
    wait_until(
        &state,
        &window,
        "乙盘失败后显示重试",
        |_, window| {
            window
                .get_items()
                .row_data(0)
                .is_some_and(|row| row.action == "重试")
        },
    )?;
    assert!(partial_b.is_file() && legacy_marker.is_file());
    assert!(!module_b.exists());

    fs::remove_file(signal_b("fail"))?;
    fs::write(signal_b("finish"), [])?;
    choose_pe("media-a");
    dismiss_notice();
    click(window.window(), 773.0, 83.0);
    wait_until(&state, &window, "重试仍发布到乙盘", |_, window| {
        window.get_task_count() == 0
    })?;
    assert!(signal_b("resumed").is_file());
    assert_eq!(fs::read(&module_b)?, PAYLOAD);
    assert!(!module_a.exists());
    assert!(!legacy_marker.exists());
    assert!(!complete_b.exists() && !partial_b.exists());

    window.invoke_action("navigate".into(), "HPMDl".into());
    assert_eq!(
        window.get_items().row_data(0).unwrap().action.as_str(),
        "下载"
    );
    choose_pe("media-b");
    assert_eq!(
        window.get_items().row_data(0).unwrap().status.as_str(),
        "已安装"
    );
    window.invoke_action("navigate".into(), "HPMMgr".into());
    assert_eq!(window.get_enabled_count(), 1);
    window.invoke_action("hpm-action".into(), MODULE.into());
    wait_until(
        &state,
        &window,
        "禁用后刷新模块管理",
        |_, window| window.get_disabled_count() == 1,
    )?;
    let disabled = module_b.with_extension("HPM.off");
    assert_eq!(fs::read(&disabled)?, PAYLOAD);
    assert!(!module_b.exists());

    window.invoke_action("hpm-action".into(), format!("{MODULE}.off").into());
    wait_until(
        &state,
        &window,
        "启用后刷新模块管理",
        |_, window| window.get_enabled_count() == 1,
    )?;
    assert_eq!(fs::read(&module_b)?, PAYLOAD);
    assert!(!disabled.exists());
    window.invoke_action("hpm-aux".into(), MODULE.into());
    wait_until(&state, &window, "删除后移除模块行", |_, window| {
        window.get_items().row_count() == 0
    })?;
    assert!(!module_b.exists());

    fs::remove_file(signal_a("resumed"))?;
    choose_pe("media-a");
    window.invoke_action("navigate".into(), "HPMDl".into());
    dismiss_notice();
    click(window.window(), 853.0, 75.0);
    wait_until(
        &state,
        &window,
        "关闭前写入模块续传文件",
        |_, window| window.get_items().row_data(0).unwrap().progress == 25.0,
    )?;
    window.invoke_action("close".into(), "".into());
    wait_until(
        &state,
        &window,
        "退出等待下载进程结束",
        |state, _| !state.closing && !state.has_active_module_downloads(),
    )?;
    assert_eq!(fs::read(&partial_a)?, b"HotP");
    assert_eq!(
        fs::read(partial_a.with_extension("part.aria2"))?,
        b"new piece map"
    );

    let catalog = state.borrow().catalog.clone();
    let mut reopened = Controller::new(paths.root.clone(), false)?;
    reopened.probe_storage = hpm_fixture_inventory;
    *state.borrow_mut() = reopened;
    state
        .borrow_mut()
        .event(&window, Event::Catalog(Ok(catalog)));
    state.borrow_mut().refresh(&window);
    wait_until(
        &state,
        &window,
        "重启后识别原模块目标",
        |state, _| !state.probing,
    )?;
    choose_pe("media-a");
    window.invoke_action("navigate".into(), "HPMDl".into());
    fs::write(signal_a("finish"), [])?;
    click(window.window(), 853.0, 75.0);
    wait_until(&state, &window, "重启后续传并发布模块", |_, _| {
        module_a.is_file()
    })?;
    assert!(signal_a("resumed").is_file());
    assert_eq!(fs::read(&module_a)?, PAYLOAD);
    assert!(!partial_a.exists());
    Ok(())
}

fn hpm_fixture_inventory(paths: &LocalPaths) -> Result<Inventory> {
    let mut installations = Vec::new();
    let shared_disk = paths.root.join("shared-disk").exists();
    let mut volumes = ["media-a", "media-b"];
    if shared_disk && paths.root.join("reverse-partitions").exists() {
        volumes.reverse();
    }
    for id in volumes {
        let root = paths.root.join(id);
        if let Some(install) = local::read_pe_install(&root)? {
            installations.push(Drive {
                id: if !shared_disk {
                    id.into()
                } else if installations.is_empty() {
                    "shared-disk".into()
                } else {
                    format!("shared-disk@{}", root.display())
                },
                disk_id: if shared_disk { "shared-disk" } else { id }.into(),
                is_usb: true,
                identity_verified: true,
                root: Some(root),
                pe_version: install.release_id.map(|id| id.to_string()),
                ..Drive::default()
            });
        }
    }
    Ok(Inventory {
        installations,
        ..Inventory::default()
    })
}

fn wait_until(
    state: &RefCell<Controller>,
    window: &AppWindow,
    operation: &str,
    completed: impl Fn(&Controller, &AppWindow) -> bool,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        state.borrow_mut().tick(window);
        if completed(&state.borrow(), window) {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "{operation}超时：{} {}",
            window.get_notification_title(),
            window.get_notification_text()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn fixture_iso() -> Vec<u8> {
    const SECTOR_SIZE: u16 = 2048;
    const SECTORS: u32 = 24;
    let sector_size = usize::from(SECTOR_SIZE);
    let mut bytes = vec![0; sector_size * SECTORS as usize];
    let descriptor = &mut bytes[16 * sector_size..17 * sector_size];
    descriptor[..7].copy_from_slice(b"\x01CD001\x01");
    descriptor[80..84].copy_from_slice(&SECTORS.to_le_bytes());
    descriptor[84..88].copy_from_slice(&SECTORS.to_be_bytes());
    descriptor[128..130].copy_from_slice(&SECTOR_SIZE.to_le_bytes());
    descriptor[130..132].copy_from_slice(&SECTOR_SIZE.to_be_bytes());
    bytes
}

#[test]
fn compact_sidebar_installs_route_on_a_submenu_click() -> Result<()> {
    use slint::platform::{Key, WindowEvent};

    i_slint_backend_testing::init_no_event_loop();
    let temporary = tempfile::tempdir()?;
    let controller = Rc::new(RefCell::new(Controller::new(
        temporary.path().to_owned(),
        true,
    )?));
    let window = AppWindow::new()?;
    window.window().set_size(slint::PhysicalSize::new(900, 640));
    window.set_sidebar_collapsed(true);
    let handle = window.as_weak();
    let state = Rc::clone(&controller);
    window.on_action(move |action, value| {
        if let Some(window) = handle.upgrade() {
            state.borrow_mut().action(&window, &action, &value);
        }
    });
    controller.borrow_mut().start(&window);
    window.show()?;

    click(window.window(), 420.0, 20.0);
    // Tab from the header to Install, then Modules. Enter leaves both groups closed.
    for key in [
        Key::Tab,
        Key::Tab,
        Key::Tab,
        Key::Tab,
        Key::Return,
        Key::Tab,
        Key::Return,
    ] {
        let text = slint::SharedString::from(key);
        window
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    }
    assert_eq!(window.get_active_page().as_str(), "Home");

    click(window.window(), 27.0, 114.0);
    assert_eq!(window.get_active_page().as_str(), "Home");
    click(window.window(), 109.0, 157.0);
    assert_eq!(window.get_active_page().as_str(), "SetupToUDisk");
    assert!(window.get_sidebar_collapsed());
    Ok(())
}

#[test]
fn native_docs_start_on_the_landing_page_and_reset_on_reentry() -> Result<()> {
    use slint::platform::{Key, WindowEvent};
    use slint::{Model, SharedString, StyledText};

    i_slint_backend_testing::init_no_event_loop();
    let temporary = tempfile::tempdir()?;
    let mut controller = Controller::new(temporary.path().to_owned(), true)?;
    let window = AppWindow::new()?;
    window.window().set_size(slint::PhysicalSize::new(900, 640));
    controller.start(&window);
    let controller = RefCell::new(controller);
    let help_links = Rc::new(RefCell::new(Vec::new()));
    let handled_links = Rc::clone(&help_links);
    let weak = window.as_weak();
    window.on_action(move |action, value| {
        if let Some(window) = weak.upgrade() {
            if action == "help-link" {
                handled_links.borrow_mut().push(value.clone());
            }
            controller.borrow_mut().action(&window, &action, &value);
        }
    });
    window.show()?;

    let landing_markdown = crate::help::display_markdown(crate::help::HOME_TOPIC).unwrap();
    let landing_text = StyledText::from_markdown(&landing_markdown)?;
    let assert_landing = || {
        assert_eq!(window.get_active_page().as_str(), "Docs");
        assert_eq!(window.get_selected_category().as_str(), "index");
        assert_eq!(window.get_docs_text(), landing_text);
        assert_eq!(window.get_items().row_count(), 0);
    };

    window.invoke_action("navigate".into(), "Docs".into());
    assert_landing();
    window.invoke_action("help-search".into(), "如何进入HotPE".into());
    assert!(
        window
            .get_items()
            .iter()
            .any(|item| item.id == "/course/intohotpe.html#如何进入hotpe")
    );
    window.invoke_action("help-search".into(), "".into());
    assert_landing();

    let press = |text: SharedString| {
        window
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    };
    let repository = "https://github.com/VirtualHotBar/HotPEToolBox";
    click(window.window(), 373.0, 344.0);
    press(Key::Return.into());
    assert_eq!(help_links.borrow().as_slice(), [repository, repository]);
    assert_landing();

    press(Key::Backtab.into());
    press(" ".into());
    assert_eq!(help_links.borrow().last().unwrap().as_str(), "/started");
    assert_eq!(window.get_selected_category().as_str(), "started");
    assert!(window.get_items().row_count() > 20);
    window.invoke_action("help-link".into(), "https://docs.hotpe.top/".into());
    assert_landing();
    click(window.window(), 263.0, 344.0);
    assert_eq!(help_links.borrow().last().unwrap().as_str(), "/started");
    assert_eq!(window.get_selected_category().as_str(), "started");

    window.invoke_action("help-open".into(), "course/install".into());
    click(window.window(), 228.0, 71.0);
    assert_landing();
    window.invoke_action("help-open".into(), "course/install".into());
    window.invoke_action("help-search".into(), "安装".into());
    window.invoke_action("navigate".into(), "Home".into());
    window.invoke_action("navigate".into(), "Docs".into());
    assert_landing();
    Ok(())
}

#[test]
fn native_docs_search_draft_clears_when_opening_results_and_home() -> Result<()> {
    use slint::Model;
    use slint::platform::{Key, WindowEvent};

    const AIDA64_RESULT: &str = "/devdoc/hpm_con.html#模块投稿";
    i_slint_backend_testing::init_no_event_loop();
    let temporary = tempfile::tempdir()?;
    let mut controller = Controller::new(temporary.path().to_owned(), true)?;
    let window = AppWindow::new()?;
    window.window().set_size(slint::PhysicalSize::new(900, 640));
    controller.start(&window);
    let controller = Rc::new(RefCell::new(controller));
    let action_controller = Rc::clone(&controller);
    let weak = window.as_weak();
    window.on_action(move |action, value| {
        if let Some(window) = weak.upgrade() {
            action_controller
                .borrow_mut()
                .action(&window, &action, &value);
        }
    });
    window.show()?;
    click(window.window(), 72.0, 467.0);
    assert_eq!(window.get_active_page().as_str(), "Docs");

    let key = |text: slint::SharedString| {
        window
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    };
    let assert_opened = |reference: &str| {
        let (topic, anchor) = crate::help::search_result_target(reference).unwrap();
        assert_eq!(window.get_selected_category().as_str(), topic);
        assert_eq!(
            controller.borrow().help_anchor_prefix,
            crate::help::anchor_prefix(topic, &anchor).unwrap()
        );
        assert!(window.get_docs_search_query().is_empty());
    };
    let search_aida64 = || {
        click(window.window(), 372.0, 68.0);
        for character in ["a", "i", "d", "a", "6", "4"] {
            key(character.into());
        }
        assert_eq!(window.get_docs_search_query().as_str(), "aida64");
        let results = window.get_items();
        assert_eq!(results.row_data(0).unwrap().id, AIDA64_RESULT);
        assert_eq!(results.row_data(0).unwrap().title, "模块投稿");
        assert!(results.row_count() < crate::help::sidebar_topics().count());
    };

    search_aida64();
    click(window.window(), 255.0, 137.0);
    assert_opened(AIDA64_RESULT);
    assert_eq!(
        window.get_items().row_count(),
        crate::help::sidebar_topics().count()
    );

    search_aida64();
    click(window.window(), 228.0, 71.0);
    assert_eq!(window.get_selected_category().as_str(), "index");
    assert!(window.get_docs_search_query().is_empty());
    assert_eq!(window.get_items().row_count(), 0);

    search_aida64();
    key(Key::Return.into());
    assert_opened(AIDA64_RESULT);
    assert_eq!(
        window.get_items().row_count(),
        crate::help::sidebar_topics().count()
    );

    click(window.window(), 372.0, 68.0);
    key(" ".into());
    key(Key::DownArrow.into());
    key(Key::Return.into());
    assert_eq!(window.get_selected_category().as_str(), "devdoc/hpm_con");
    assert_eq!(window.get_docs_search_query().as_str(), " ");
    assert_eq!(
        window.get_items().row_count(),
        crate::help::sidebar_topics().count()
    );
    for character in ["z", "z", "z", "7", "q"] {
        key(character.into());
    }
    key(Key::UpArrow.into());
    key(Key::Return.into());
    assert_eq!(window.get_selected_category().as_str(), "devdoc/hpm_con");
    assert_eq!(window.get_docs_search_query().as_str(), " zzz7q");
    assert_eq!(window.get_items().row_count(), 0);

    let search_content = || {
        click(window.window(), 372.0, 68.0);
        key("内".into());
        key("容".into());
        assert_eq!(window.get_docs_search_query().as_str(), "内容");
        let results = window.get_items();
        assert!(results.row_count() > 2);
        assert_eq!(
            results.row_data(0).unwrap().id,
            "/cooperation/ComPE.html#内容"
        );
        assert_eq!(results.row_data(0).unwrap().detail, "ComPE");
        results
    };
    click(window.window(), 228.0, 71.0);
    let results = search_content();
    key(Key::DownArrow.into());
    key(Key::Return.into());
    assert_opened(&results.row_data(1).unwrap().id);

    let results = search_content();
    key(Key::UpArrow.into());
    key(Key::Return.into());
    assert_opened(&results.row_data(results.row_count() - 1).unwrap().id);

    let results = search_content();
    key(Key::UpArrow.into());
    key(Key::DownArrow.into());
    key(Key::Return.into());
    assert_opened(&results.row_data(0).unwrap().id);

    search_content();
    key(Key::DownArrow.into());
    key(Key::Backspace.into());
    let first_edited_result = window.get_items().row_data(0).unwrap().id;
    assert_eq!(window.get_docs_search_query().as_str(), "内");
    key(Key::Return.into());
    assert_opened(&first_edited_result);

    click(window.window(), 228.0, 71.0);
    search_aida64();
    window.invoke_action("help-link".into(), "/started".into());
    assert_eq!(window.get_selected_category().as_str(), "started");
    assert!(window.get_docs_search_query().is_empty());
    assert_eq!(
        window.get_items().row_count(),
        crate::help::sidebar_topics().count()
    );

    let review = "/devdoc/hpm_con.html#审核结果";
    click(window.window(), 372.0, 68.0);
    for character in ["审", "核", "结", "果"] {
        key(character.into());
    }
    assert_eq!(window.get_items().row_count(), 1);
    assert_eq!(window.get_items().row_data(0).unwrap().id, review);
    key(Key::Return.into());
    assert_opened(review);
    window.invoke_action("help-open".into(), "started".into());
    window.invoke_action("help-link".into(), review.into());
    assert_eq!(window.get_selected_category().as_str(), "started");
    Ok(())
}

#[test]
fn native_docs_resolve_pinned_and_self_fragments_offline() -> Result<()> {
    use slint::{Model, StyledText};

    i_slint_backend_testing::init_no_event_loop();
    let temporary = tempfile::tempdir()?;
    let mut controller = Controller::new(temporary.path().to_owned(), true)?;
    let window = AppWindow::new()?;
    controller.start(&window);
    controller.action(&window, "navigate", "Docs");

    let assert_anchor = |topic: &str, heading: &str| -> Result<()> {
        assert_eq!(window.get_selected_category().as_str(), topic);
        let prefix =
            crate::help::anchor_prefix(topic, heading).context("missing fixture heading")?;
        assert_eq!(
            window.get_docs_anchor_prefix(),
            StyledText::from_markdown(&prefix)?
        );
        let article = crate::help::display_markdown(topic).context("missing fixture article")?;
        assert_eq!(window.get_docs_text(), StyledText::from_markdown(&article)?);
        Ok(())
    };

    controller.action(&window, "help-open", "devdoc/hpm_con");
    let thanks = "https://docs.hotpe.top/overview/thanks.html#%E6%A8%A1%E5%9D%97";
    assert!(
        crate::help::body("devdoc/hpm_con")
            .unwrap()
            .contains(thanks)
    );
    controller.action(&window, "help-link", thanks);
    assert_anchor("overview/thanks", "模块")?;
    let previous_scroll = window.get_docs_scroll_revision();
    controller.action(&window, "help-link", "#%E6%A8%A1%E5%9D%97");
    assert_anchor("overview/thanks", "模块")?;
    assert_ne!(window.get_docs_scroll_revision(), previous_scroll);

    controller.action(&window, "help-open", "cooperation/standard");
    let api = "/devdoc/API.html#%E8%8E%B7%E5%8F%96hotpe%E6%A8%A1%E5%9D%97%E5%88%97%E8%A1%A8";
    assert!(
        crate::help::body("cooperation/standard")
            .unwrap()
            .contains(api)
    );
    controller.action(&window, "help-link", api);
    assert_anchor("devdoc/API", "获取模块列表")?;
    let pager = window.get_categories();
    assert!(pager.row_data(0).unwrap().id.is_empty());
    assert_eq!(pager.row_data(1).unwrap().id.as_str(), "started");
    assert!(!window.get_items().iter().any(|row| row.id == "devdoc/API"));
    controller.action(&window, "help-search", "静默安装");
    assert!(
        window
            .get_items()
            .iter()
            .any(|row| row.id == "/devdoc/API.html#静默安装")
    );
    controller.action(
        &window,
        "help-link",
        "#%E6%A3%80%E6%9F%A5%E6%9B%B4%E6%96%B0",
    );
    assert_anchor("devdoc/API", "检查更新")?;
    let api_text = window.get_docs_text();
    let previous_scroll = window.get_docs_scroll_revision();
    controller.action(
        &window,
        "help-link",
        "https://docs.hotpe.top/devdoc/hpm_con.html#审核结果",
    );
    assert_eq!(window.get_docs_scroll_revision(), previous_scroll);
    assert_anchor("devdoc/API", "检查更新")?;

    for fragment in ["#%FF", "#nonexistent-heading", "#"] {
        let previous_scroll = window.get_docs_scroll_revision();
        controller.action(&window, "help-link", fragment);
        assert_eq!(window.get_selected_category().as_str(), "devdoc/API");
        assert_eq!(window.get_docs_text(), api_text);
        assert_eq!(
            window.get_docs_anchor_prefix(),
            StyledText::from_markdown("")?
        );
        assert_ne!(window.get_docs_scroll_revision(), previous_scroll);
    }
    controller.action(&window, "help-link", "/devdoc/hpm_con.html#投稿途径");
    assert_anchor("devdoc/hpm_con", "投稿途径")?;
    controller.action(&window, "help-open", "devdoc/hpm_con");
    assert_eq!(
        window.get_docs_anchor_prefix(),
        StyledText::from_markdown("")?
    );
    Ok(())
}

#[test]
fn native_pointer_events_open_wallpaper_preview_and_follow_help_pager() -> Result<()> {
    use slint::platform::{Key, PointerEventButton, WindowEvent};
    use slint::{Image, LogicalPosition, PhysicalSize, Rgba8Pixel, SharedPixelBuffer, StyledText};

    i_slint_backend_testing::init_no_event_loop();
    let window = AppWindow::new()?;
    window.window().set_size(PhysicalSize::new(900, 640));
    window.set_active_page("Setting".into());
    window.set_theme_mode("dark".into());
    window.set_wallpaper(Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::new(
        900, 320,
    )));
    let rotations = Rc::new(RefCell::new(Vec::new()));
    let input_sizes = Rc::clone(&rotations);
    window.on_rotate_wallpaper_left(move |image| {
        input_sizes.borrow_mut().push(image.size());
        crate::rotate_wallpaper_left(image)
    });
    let events = Rc::new(RefCell::new(Vec::new()));
    let output = Rc::clone(&events);
    window.on_action(move |action, value| {
        output
            .borrow_mut()
            .push((action.to_string(), value.to_string()));
    });
    window.show()?;

    click(window.window(), 357.0, 199.0);
    let drag_start = LogicalPosition::new(450.0, 320.0);
    let drag_end = LogicalPosition::new(90.0, 320.0);
    window.window().dispatch_event(WindowEvent::PointerMoved {
        position: drag_start,
    });
    window.window().dispatch_event(WindowEvent::PointerPressed {
        position: drag_start,
        button: PointerEventButton::Left,
    });
    window
        .window()
        .dispatch_event(WindowEvent::PointerMoved { position: drag_end });
    window
        .window()
        .dispatch_event(WindowEvent::PointerReleased {
            position: drag_end,
            button: PointerEventButton::Left,
        });
    // The fitted wallpaper stays under this click. A displaced image would dismiss the preview.
    click(window.window(), 730.0, 320.0);
    click(window.window(), 402.0, 591.0);
    click(window.window(), 606.0, 600.0);
    assert_eq!(
        rotations.borrow().as_slice(),
        [window.get_wallpaper().size()]
    );
    // Rotation clears manual zoom and fits the portrait back into the preview.
    click(window.window(), 450.0, 85.0);
    click(window.window(), 635.0, 591.0);
    assert_eq!(
        events.borrow().last().map(|event| event.0.as_str()),
        Some("save-wallpaper-preview")
    );
    window.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Escape.into(),
    });
    window.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Escape.into(),
    });
    click(window.window(), 357.0, 199.0);
    click(window.window(), 575.0, 591.0);
    click(window.window(), 402.0, 591.0);
    click(window.window(), 606.0, 600.0);
    assert_eq!(
        rotations.borrow().as_slice(),
        [window.get_wallpaper().size(); 2]
    );
    // Actual-size mode brings back the full-height portrait after a manual zoom.
    click(window.window(), 450.0, 20.0);
    click(window.window(), 635.0, 591.0);
    assert_eq!(
        events
            .borrow()
            .iter()
            .filter(|event| event.0 == "save-wallpaper-preview")
            .count(),
        2
    );
    window.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Escape.into(),
    });
    window.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Escape.into(),
    });
    click(window.window(), 491.0, 303.0);
    assert_eq!(
        events.borrow().last().map(|event| event.0.as_str()),
        Some("pick-wallpaper")
    );

    window.set_active_page("Docs".into());
    window.set_selected_category("course/install".into());
    window.set_docs_text(StyledText::from_markdown(
        "**如何安装 HotPE**\n\n测试文档。",
    )?);
    window.set_categories(view::model([
        crate::UiOption {
            id: "course/down".into(),
            label: "如何下载HotPE及模块".into(),
        },
        crate::UiOption {
            id: "course/intohotpe".into(),
            label: "如何进入HotPE".into(),
        },
    ]));
    for (x, topic) in [(300.0, "course/down"), (743.0, "course/intohotpe")] {
        // Text rasterizers can shift the footer vertically by a few pixels.
        for y in [233.0, 240.0, 249.0, 260.0] {
            click(window.window(), x, y);
        }
        assert!(
            events
                .borrow()
                .iter()
                .any(|(action, value)| action == "help-open" && value == topic),
            "点击文档翻页控件未打开 {topic}"
        );
    }
    Ok(())
}

#[test]
fn boot_wait_only_applies_to_the_selected_system_volume() -> Result<()> {
    fn inventory(paths: &LocalPaths) -> Result<Inventory> {
        let system_root = paths.root.join("system");
        let installations = ["system", "data"]
            .into_iter()
            .map(|id| Drive {
                id: id.into(),
                disk_id: "shared-disk".into(),
                root: Some(paths.root.join(id)),
                is_system: true,
                identity_verified: true,
                pe_version: Some("260123".into()),
                ..Drive::default()
            })
            .collect();
        Ok(Inventory {
            installations,
            system_root: Some(system_root),
            ..Inventory::default()
        })
    }

    i_slint_backend_testing::init_no_event_loop();
    let temp = tempfile::tempdir()?;
    let mut controller = Controller::new(temp.path().into(), false)?;
    controller.probe_storage = inventory;
    controller.config.settings.boot_wait_seconds = 37;
    let paths = controller.paths.clone();
    for id in ["system", "data"] {
        let root = paths.root.join(id);
        fs::create_dir_all(root.join("HotProgMods"))?;
        local::write_pe_install(&root, "System", 260123)?;
    }
    let system_wallpaper = paths.root.join("system/HotPE/wallpaper.jpg");
    let data_wallpaper = paths.root.join("data/HotPE/wallpaper.jpg");
    let selected_wallpaper = paths.root.join("picked.jpg");
    fs::write(&system_wallpaper, b"\xff\xd8\xfforiginal")?;
    fs::write(&selected_wallpaper, b"\xff\xd8\xffpicked")?;
    let state = RefCell::new(controller);
    let window = AppWindow::new()?;
    let detected = inventory(&paths)?;
    let data_choice = pe_choice_id(&detected.installations[1]);
    let system_choice = pe_choice_id(&detected.installations[0]);
    state
        .borrow_mut()
        .event(&window, Event::Inventory(Ok(detected)));
    state.borrow_mut().action(&window, "navigate", "Setting");
    state
        .borrow_mut()
        .action(&window, "select-pe-drive", &data_choice);
    assert!(!window.get_boot_wait_visible());

    state.borrow_mut().wallpaper = Some(selected_wallpaper);
    state
        .borrow_mut()
        .action(&window, "save-pe-settings", "unused on a non-system volume");
    wait_until(
        &state,
        &window,
        "只保存数据卷的壁纸",
        |_, window| window.get_notification_text() == "设置保存成功!",
    )?;
    assert_eq!(fs::read(data_wallpaper)?, b"\xff\xd8\xffpicked");
    assert_eq!(fs::read(system_wallpaper)?, b"\xff\xd8\xfforiginal");
    assert_eq!(Config::load(&paths.config)?.settings.boot_wait_seconds, 37);

    state
        .borrow_mut()
        .action(&window, "select-pe-drive", &system_choice);
    assert!(window.get_boot_wait_visible());
    state.borrow_mut().action(&window, "save-pe-settings", "2");
    assert_eq!(window.get_notification_title(), "操作失败");
    assert!(window.get_notification_text().contains("3 到 600 秒"));
    assert!(!window.get_locked());
    Ok(())
}

#[test]
fn system_boot_wait_accepts_native_keyboard_and_step_buttons() -> Result<()> {
    use slint::platform::{Key, WindowEvent};
    use slint::{PhysicalSize, SharedString};

    i_slint_backend_testing::init_no_event_loop();
    let window = AppWindow::new()?;
    window.window().set_size(PhysicalSize::new(900, 640));
    window.set_active_page("Setting".into());
    window.set_boot_wait(3);
    let saved = Rc::new(RefCell::new(SharedString::default()));
    let output = Rc::clone(&saved);
    window.on_action(move |action, value| {
        if action == "save-pe-settings" {
            *output.borrow_mut() = value;
        }
    });
    window.show()?;

    let press = |text: SharedString| {
        window
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    };
    let with_shift = |input: &dyn Fn()| {
        window.window().dispatch_event(WindowEvent::KeyPressed {
            text: Key::Shift.into(),
        });
        input();
        window.window().dispatch_event(WindowEvent::KeyReleased {
            text: Key::Shift.into(),
        });
    };
    let save = |expected: &str| {
        *saved.borrow_mut() = SharedString::default();
        click(window.window(), 842.0, 370.0);
        assert_eq!(saved.borrow().as_str(), expected);
    };

    click(window.window(), 795.0, 160.0);
    save("3");
    click(window.window(), 795.0, 144.0);
    save("4");
    with_shift(&|| click(window.window(), 795.0, 144.0));
    save("14");
    with_shift(&|| click(window.window(), 795.0, 160.0));
    save("4");
    with_shift(&|| click(window.window(), 795.0, 160.0));
    save("4");

    // Click the input padding, then edit the focused value without the pointer.
    click(window.window(), 708.0, 150.0);
    press(Key::UpArrow.into());
    save("5");
    click(window.window(), 708.0, 150.0);
    with_shift(&|| press(Key::UpArrow.into()));
    save("15");
    click(window.window(), 708.0, 150.0);
    with_shift(&|| press(Key::DownArrow.into()));
    with_shift(&|| press(Key::DownArrow.into()));
    save("5");
    click(window.window(), 722.0, 150.0);
    press(Key::End.into());
    press(Key::Backspace.into());
    for digit in ["6", "0", "1"] {
        press(digit.into());
    }
    press(Key::Return.into());
    save("600");

    click(window.window(), 708.0, 150.0);
    press(Key::Home.into());
    for _ in 0..3 {
        press(Key::Delete.into());
    }
    for digit in ["5", "9", "5"] {
        press(digit.into());
    }
    with_shift(&|| press(Key::UpArrow.into()));
    save("595");
    with_shift(&|| click(window.window(), 795.0, 144.0));
    save("595");

    window.set_boot_wait_visible(false);
    click(window.window(), 795.0, 144.0);
    window.set_boot_wait_visible(true);
    save("3");
    Ok(())
}

#[test]
fn settings_drive_link_is_clickable_only_with_multiple_installations() -> Result<()> {
    use slint::SharedString;
    use slint::platform::{Key, WindowEvent};

    let system = crate::UiOption {
        id: "system".into(),
        label: r"C:\".into(),
    };
    let removable = crate::UiOption {
        id: "removable".into(),
        label: r"E:\".into(),
    };
    i_slint_backend_testing::init_no_event_loop();
    let window = AppWindow::new()?;
    window.window().set_size(slint::PhysicalSize::new(900, 640));
    window.set_active_page("Setting".into());
    window.set_pe_drives(view::model([system.clone(), removable]));
    window.set_selected_pe_drive("system".into());
    let chosen = Rc::new(std::cell::Cell::new(0));
    let selected = Rc::new(RefCell::new(SharedString::default()));
    let output = Rc::clone(&chosen);
    let selection = Rc::clone(&selected);
    let weak = window.as_weak();
    window.on_action(move |action, value| {
        if let Some(window) = weak.upgrade() {
            match action.as_str() {
                "choose-pe-drive" => {
                    output.set(output.get() + 1);
                    window.set_choose_pe_drive(true);
                }
                "select-pe-drive" => {
                    *selection.borrow_mut() = value;
                    window.set_choose_pe_drive(false);
                }
                _ => {}
            }
        }
    });
    window.show()?;

    let press = |text: SharedString| {
        window
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    };
    click(window.window(), 332.0, 577.0);
    assert_eq!(chosen.get(), 1);
    assert!(window.get_choose_pe_drive());
    press(Key::Return.into());
    assert!(window.get_choose_pe_drive());
    press(Key::DownArrow.into());
    press(Key::Return.into());
    assert!(window.get_choose_pe_drive());
    assert!(selected.borrow().is_empty());

    for direction in [Key::Tab, Key::Backtab] {
        for _ in 0..6 {
            press(direction.into());
            press("x".into());
        }
    }
    assert!(window.get_query().is_empty());
    press(Key::Return.into());
    press(Key::Backtab.into());
    assert!(selected.borrow().is_empty());
    press(Key::Return.into());
    assert_eq!(selected.borrow().as_str(), "removable");
    assert!(!window.get_choose_pe_drive());

    click(window.window(), 379.0, 577.0);
    assert_eq!(chosen.get(), 1);
    window.set_pe_drives(view::model([system]));
    click(window.window(), 332.0, 577.0);
    assert_eq!(chosen.get(), 1);
    Ok(())
}

#[test]
fn usb_chooser_tab_exits_without_selecting_the_highlighted_disk() -> Result<()> {
    use slint::platform::{Key, WindowEvent};
    use slint::{ModelRc, PhysicalSize, SharedString, VecModel};

    i_slint_backend_testing::init_no_event_loop();
    let window = AppWindow::new()?;
    window.window().set_size(PhysicalSize::new(900, 640));
    window.set_active_page("SetupToUDisk".into());
    window.set_selected_drive("original".into());
    window.set_drives(ModelRc::new(VecModel::from(vec![
        crate::UiOption {
            id: "original".into(),
            label: "3:测试U盘(32 GB,E:)".into(),
        },
        crate::UiOption {
            id: "other".into(),
            label: "4:测试U盘(32 GB,F:)".into(),
        },
    ])));
    let actions = Rc::new(RefCell::new(Vec::new()));
    let captured = Rc::clone(&actions);
    window.on_action(move |action, value| {
        captured.borrow_mut().push((action, value));
    });
    window.show()?;

    let press = |key: Key| {
        let text: SharedString = key.into();
        window
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    };
    click(window.window(), 487.0, 367.0);
    press(Key::DownArrow);
    press(Key::Tab);
    assert!(actions.borrow().is_empty());
    press(Key::Return);
    assert_eq!(*actions.borrow(), [("refresh-disks".into(), "".into())]);

    press(Key::Backtab);
    press(Key::Return);
    press(Key::DownArrow);
    press(Key::Backtab);
    assert_eq!(*actions.borrow(), [("refresh-disks".into(), "".into())]);
    press(Key::Tab);
    press(Key::Return);
    press(Key::DownArrow);
    press(Key::Return);
    assert_eq!(
        *actions.borrow(),
        [
            ("refresh-disks".into(), "".into()),
            ("select-drive".into(), "other".into()),
        ]
    );
    Ok(())
}

#[test]
fn compact_usb_chooser_dismisses_without_changing_the_selected_disk() -> Result<()> {
    use slint::platform::WindowEvent;
    use slint::{ModelRc, PhysicalSize, VecModel};

    i_slint_backend_testing::init_no_event_loop();
    let window = AppWindow::new()?;
    window
        .window()
        .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.25 });
    window.window().set_size(PhysicalSize::new(1000, 750));
    window.set_active_page("SetupToUDisk".into());
    window.set_selected_drive("drive-2".into());
    window.set_drives(ModelRc::new(VecModel::from_iter((1..=7).map(|index| {
        crate::UiOption {
            id: format!("drive-{index}").into(),
            label: format!("{index}:测试U盘").into(),
        }
    }))));
    let actions = Rc::new(RefCell::new(Vec::new()));
    let captured = Rc::clone(&actions);
    window.on_action(move |action, value| {
        captured.borrow_mut().push((action, value));
    });
    window.show()?;

    click(window.window(), 470.0, 372.0);
    click(window.window(), 470.0, 372.0);
    assert!(actions.borrow().is_empty());

    click(window.window(), 470.0, 372.0);
    click(window.window(), 470.0, 335.0);
    assert_eq!(
        *actions.borrow(),
        [("select-drive".into(), "drive-7".into())]
    );
    Ok(())
}

#[test]
fn usb_warnings_restore_trigger_focus_and_reject_reused_disk_numbers() -> Result<()> {
    use slint::platform::{Key, WindowEvent};
    use slint::{Model, SharedString};

    i_slint_backend_testing::init_no_event_loop();
    let temporary = tempfile::tempdir()?;
    let paths = LocalPaths::new(temporary.path().to_owned());
    paths.ensure_directories()?;
    fs::write(paths.pe_cache.join("HotPE.260123.ISO"), fixture_iso())?;
    let state = Rc::new(RefCell::new(Controller::new(paths.root, false)?));
    let window = AppWindow::new()?;
    window.window().set_size(slint::PhysicalSize::new(900, 640));
    let weak = window.as_weak();
    let controller = Rc::clone(&state);
    window.on_action(move |action, value| {
        if let Some(window) = weak.upgrade() {
            controller.borrow_mut().action(&window, &action, &value);
        }
    });
    let disk = |id: &str, number: u32, mounts: &[&str]| Drive {
        id: id.into(),
        disk_id: id.into(),
        disk_number: number,
        name: "测试U盘".into(),
        size_label: "32 GB".into(),
        is_usb: true,
        identity_verified: true,
        root: mounts.first().map(PathBuf::from),
        mounted_roots: mounts.iter().map(PathBuf::from).collect(),
        ..Drive::default()
    };
    state.borrow_mut().event(
        &window,
        Event::ImageCache(local::scan_iso_cache(&paths.pe_cache)),
    );
    state.borrow_mut().event(
        &window,
        Event::Inventory(Ok(Inventory {
            drives: vec![
                disk("original", 3, &[r"E:\", r"G:\"]),
                disk("other", 4, &[r"H:\"]),
            ],
            ..Inventory::default()
        })),
    );
    window.invoke_action("navigate".into(), "SetupToUDisk".into());
    window.show()?;

    let options = window.get_drives();
    assert_eq!(
        options.row_data(0).unwrap().label.as_str(),
        "3:测试U盘(32 GB,E:,G:)"
    );
    assert_eq!(
        options.row_data(1).unwrap().label.as_str(),
        "4:测试U盘(32 GB,H:)"
    );

    let press = |key: Key| {
        let text: SharedString = key.into();
        window
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    };
    let open_install = || {
        click(window.window(), 534.0, 421.0);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
        assert_eq!(window.get_dialog_title().as_str(), "请确认");
        assert!(window.get_dialog_text().contains("3:测试U盘(32 GB,E:,G:)"));
        assert!(matches!(
            state.borrow().pending.as_ref(),
            Some(Pending::Install(Operation::InstallUsb, Some(id))) if id == "original"
        ));
    };
    let assert_cancelled = || {
        assert!(window.get_dialog_title().is_empty());
        assert!(state.borrow().pending.is_none());
        assert!(state.borrow().busy.is_none());
        assert_eq!(window.get_active_page().as_str(), "SetupToUDisk");
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
    };

    open_install();
    press(Key::Escape);
    assert_cancelled();
    press(Key::Return);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
    assert!(window.get_dialog_confirm());
    assert_eq!(window.get_dialog_title().as_str(), "请确认");
    press(Key::Return);
    assert_cancelled();
    open_install();
    click(window.window(), 40.0, 200.0);
    assert_cancelled();

    window.invoke_action("select-drive".into(), "other".into());
    window.invoke_action("install-usb".into(), "original".into());
    assert!(window.get_notification_text().contains("目标 U 盘已变更"));
    assert_cancelled();

    window.invoke_action("dismiss-notification".into(), "".into());
    window.invoke_action("select-drive".into(), "original".into());
    open_install();
    state.borrow_mut().event(
        &window,
        Event::Inventory(Ok(Inventory {
            drives: vec![disk("replacement", 3, &[r"F:\"])],
            ..Inventory::default()
        })),
    );
    assert_eq!(window.get_selected_drive().as_str(), "replacement");
    press(Key::Tab);
    press(Key::Return);
    assert!(window.get_dialog_title().is_empty());
    assert!(window.get_notification_text().contains("目标 U 盘已变更"));
    assert!(state.borrow().busy.is_none());

    state.borrow_mut().event(
        &window,
        Event::Inventory(Ok(Inventory {
            drives: vec![Drive {
                pe_version: Some("260123".into()),
                ..disk("replacement", 3, &[r"F:\"])
            }],
            ..Inventory::default()
        })),
    );
    click(window.window(), 534.0, 421.0);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
    assert!(window.get_dialog_text().contains("还原U盘"));
    assert!(matches!(
        state.borrow().pending.as_ref(),
        Some(Pending::Install(Operation::RestoreUsb, Some(id))) if id == "replacement"
    ));
    click(window.window(), 40.0, 200.0);
    assert_cancelled();
    press(Key::Return);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
    assert!(window.get_dialog_text().contains("还原U盘"));
    press(Key::Escape);
    assert_cancelled();
    Ok(())
}

#[test]
fn update_confirmation_cycles_focus_and_uses_the_intended_keyboard_action() -> Result<()> {
    use slint::platform::{Key, WindowEvent};

    i_slint_backend_testing::init_no_event_loop();
    let window = AppWindow::new()?;
    window.window().set_size(slint::PhysicalSize::new(900, 640));
    window.set_dialog_confirm(true);
    window.set_dialog_details(view::model([crate::UiOption {
        id: "更新版本".into(),
        label: "HotPE Client (id260304)".into(),
    }]));
    let events = Rc::new(RefCell::new(Vec::new()));
    let output = Rc::clone(&events);
    let weak = window.as_weak();
    window.on_action(move |action, value| {
        if action == "confirm"
            && let Some(window) = weak.upgrade()
        {
            window.set_dialog_title("".into());
        }
        output.borrow_mut().push((action, value));
    });
    window.show()?;

    let press = |text: slint::SharedString| {
        window
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    };
    let show_update = || {
        window.set_dialog_title("客户端有新版本发布，是否更新？".into());
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
    };
    for (keys, expected) in [
        (vec![Key::Return], "no"),
        (vec![Key::Escape], "no"),
        (vec![Key::Tab, Key::Return], "yes"),
        (vec![Key::Tab, Key::Tab, Key::Return], "no"),
        (vec![Key::Backtab, Key::Backtab, Key::Return], "yes"),
        (
            vec![
                Key::Tab,
                Key::Tab,
                Key::Tab,
                Key::Tab,
                Key::Tab,
                Key::Return,
            ],
            "no",
        ),
    ] {
        events.borrow_mut().clear();
        show_update();
        for key in keys {
            press(key.into());
        }
        assert_eq!(*events.borrow(), [("confirm".into(), expected.into())]);
        assert!(window.get_dialog_title().is_empty());
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
    }

    events.borrow_mut().clear();
    show_update();
    click(window.window(), 235.0, 320.0);
    assert!(events.borrow().is_empty());
    assert!(!window.get_dialog_title().is_empty());

    click(window.window(), 30.0, 320.0);
    assert_eq!(*events.borrow(), [("confirm".into(), "no".into())]);
    assert!(window.get_dialog_title().is_empty());
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));

    click(window.window(), 450.0, 20.0);
    press("a".into());
    assert_eq!(window.get_query().as_str(), "a");
    show_update();
    press(Key::Escape.into());
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
    press("b".into());
    assert_eq!(window.get_query().as_str(), "ab");
    Ok(())
}

#[test]
fn module_manage_delete_activates_on_space_release() -> Result<()> {
    use slint::platform::{Key, WindowEvent};

    i_slint_backend_testing::init_no_event_loop();
    let window = AppWindow::new()?;
    window.window().set_size(slint::PhysicalSize::new(900, 640));
    window.set_active_page("HPMMgr".into());
    window.set_enabled_count(1);
    window.set_items(view::model([crate::UiRow {
        id: "enabled-row".into(),
        title: "磁盘工具".into(),
        action: "禁用".into(),
        auxiliary: "删除".into(),
        enabled: true,
        ..Default::default()
    }]));
    let events = Rc::new(RefCell::new(Vec::new()));
    let output = Rc::clone(&events);
    window.on_action(move |action, value| output.borrow_mut().push((action, value)));
    window.show()?;

    let key_down = |text| {
        window
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text })
    };
    let key_up = |text| {
        window
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text })
    };
    let tap = |key: Key| {
        key_down(key.into());
        key_up(key.into());
    };
    let delete = [("hpm-aux".into(), "enabled-row".into())];
    click(window.window(), 762.0, 126.0);
    assert_eq!(
        *events.borrow(),
        [("hpm-action".into(), "enabled-row".into())]
    );
    events.borrow_mut().clear();
    tap(Key::Tab);

    key_down(" ".into());
    key_down(" ".into());
    assert!(events.borrow().is_empty());
    key_up(" ".into());
    assert_eq!(*events.borrow(), delete);

    events.borrow_mut().clear();
    key_down(" ".into());
    tap(Key::Tab);
    tap(Key::Backtab);
    key_up(" ".into());
    assert!(events.borrow().is_empty());

    key_down(Key::Return.into());
    assert_eq!(*events.borrow(), delete);
    key_up(Key::Return.into());
    assert_eq!(*events.borrow(), delete);

    events.borrow_mut().clear();
    click(window.window(), 822.0, 126.0);
    assert_eq!(*events.borrow(), delete);
    Ok(())
}

fn click(window: &slint::Window, x: f32, y: f32) {
    use slint::LogicalPosition;
    use slint::platform::{PointerEventButton, WindowEvent};

    let position = LogicalPosition::new(x, y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
}
