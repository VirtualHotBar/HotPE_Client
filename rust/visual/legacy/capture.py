"""Capture legacy renderer fixtures from a loopback-only static bundle."""

import argparse
from contextlib import contextmanager
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import shutil
from threading import Thread
from urllib.parse import urlencode

from measure import measure_home
from playwright.sync_api import sync_playwright

FIXTURES = {
    "Home": (None, {}, "欢迎使用HotPE客户端！"),
    "HomeLight": (None, {"mode": "light", "state": "noDown"}, "欢迎使用HotPE客户端！"),
    "SetupToSys": ("安装到系统", {}, "将HotPE安装到本地的硬盘中，方便日常维护使用"),
    "SetupToSysInstalled": ("安装到系统", {"system": "installed"}, "已安装到系统"),
    "SetupToUDisk": ("安装到U盘", {}, "将HotPE安装到U盘中，随身携带"),
    "SetupToUDiskNew": ("安装到U盘", {"usb": "new"}, "将HotPE安装到U盘中，随身携带"),
    "UsbInstallConfirmDark": ("安装到U盘", {"usb": "new"}, "请确认"),
    "UsbRestoreConfirmLight": ("安装到U盘", {"mode": "light"}, "请确认"),
    "MakeISO": ("生成ISO镜像", {}, "生成ISO镜像"),
    "HPMDl": ("下载模块", {}, "磁盘维护工具"),
    "HPMMgr": ("模块管理", {}, "已启用："),
    "HPMMgrLongPreinstall": ("模块管理", {"hpm": "long-preinstall"}, "预装"),
    "TaskMgr": ("任务管理", {}, "连接超时"),
    "Docs": ("文档", {}, ""),
    "Setting": ("设置", {}, "未自定义，请选择"),
    "SettingSystemDark": ("设置", {"system": "installed"}, "启动选择等待时间"),
    "SettingSystemLight": ("设置", {"system": "installed", "mode": "light"}, "启动选择等待时间"),
    "UpdateDark": (None, {"update": "client"}, "客户端有新版本发布，是否更新？"),
    "UpdateLight": (None, {"update": "client", "mode": "light"}, "客户端有新版本发布，是否更新？"),
}
USB_WARNING_ACTIONS = {
    "UsbInstallConfirmDark": "开始安装",
    "UsbRestoreConfirmLight": "还原U盘",
}


class QuietStaticHandler(SimpleHTTPRequestHandler):
    def log_message(self, message, *args):
        pass


@contextmanager
def serve_bundle(directory):
    handler = partial(QuietStaticHandler, directory=str(directory))
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}"
        finally:
            server.shutdown()
            thread.join()


def capture(browser, origin, shots, name, fixture, scale):
    route, params, ready_text = fixture
    size = {"width": 800, "height": 600} if scale == 1.25 else {"width": 900, "height": 640}
    page = browser.new_page(
        viewport=size,
        device_scale_factor=scale,
        locale="zh-CN",
        service_workers="block",
    )
    try:
        page.route(
            "**/*",
            lambda request: (
                request.continue_()
                if request.request.url.startswith(origin + "/")
                else request.abort()
            ),
        )
        errors = []
        page.on("pageerror", lambda error: errors.append(str(error)))
        page.goto(origin + "/?" + urlencode(params), wait_until="domcontentloaded")
        page.get_by_text("欢迎使用HotPE客户端！", exact=True).wait_for(timeout=15000)
        if route:
            page.locator(".semi-layout-sider").get_by_text(
                route, exact=name != "TaskMgr"
            ).first.click()
        if name == "Docs":
            page.locator("iframe").wait_for()
        if name in USB_WARNING_ACTIONS:
            page.get_by_role("button", name=USB_WARNING_ACTIONS[name], exact=True).click()
        if ready_text:
            page.get_by_text(ready_text).first.wait_for(timeout=10000)
        page.mouse.move(160, 20)
        page.evaluate("document.fonts.ready")
        if errors:
            raise RuntimeError(f"{name}: {errors}")
        suffix = name if scale == 1 else name + "-125"
        page.screenshot(path=str(shots / (suffix + ".png")), animations="disabled")
        if name == "Home":
            (shots / (suffix + ".json")).write_text(
                json.dumps(measure_home(page), ensure_ascii=False, indent=2) + "\n"
            )
        print(suffix, flush=True)
    finally:
        page.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scenes", nargs="*", metavar="SCENE", help="capture only named fixtures")
    parser.add_argument("--chromium", default=shutil.which("chromium"))
    args = parser.parse_args()
    unknown = set(args.scenes) - FIXTURES.keys()
    if unknown:
        parser.error(f"unknown fixtures: {', '.join(sorted(unknown))}")
    root = Path(__file__).resolve().parent
    if not (root / ".legacy-visual-fixtures").is_file() or not (root / "dist/index.html").is_file():
        parser.error("run prepare.py and build the copied fixture before capturing")
    shots = root / "shots"
    shots.mkdir(exist_ok=True)
    with serve_bundle(root / "dist") as origin, sync_playwright() as playwright:
        browser = playwright.chromium.launch(
            executable_path=args.chromium,
            args=["--disable-background-networking"],
        )
        try:
            for name, fixture in FIXTURES.items():
                if args.scenes and name not in args.scenes:
                    continue
                for scale in ((1, 1.25) if name == "Home" else (1,)):
                    capture(browser, origin, shots, name, fixture, scale)
        finally:
            browser.close()


if __name__ == "__main__":
    main()
