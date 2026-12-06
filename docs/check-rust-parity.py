#!/usr/bin/env python3
"""Check the source wiring used by the HotPE Client Rust parity review.

The legacy Electron routes are read from archive/electron-20261206, because
main contains only the Rust implementation.
"""

from __future__ import annotations

import json
import re
import subprocess
import sys
import tomllib
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
BASELINE_REFS = (
    "archive/electron-20261206",
    "origin/archive/electron-20261206",
    "86bc29c659fa33d29bde27353896552e16ab8134",
)
BASELINE_ROUTES = {
    "Home",
    "SetupToSys",
    "SetupToUDisk",
    "MakeISO",
    "HPMDl",
    "HPMMgr",
    "TaskMgr",
    "Docs",
    "Setting",
}
PAGE_ACTIONS = {
    "dismiss-notice",
    "download-pe",
    "refresh-disks",
    "select-drive",
    "select-category",
    "hpm-action",
    "hpm-aux",
    "install-system",
    "update-system",
    "uninstall-system",
    "install-usb",
    "update-usb",
    "restore-usb",
    "export-iso",
    "pick-wallpaper",
    "save-pe-settings",
    "save-client-settings",
    "set-theme",
    "select-pe-drive",
    "show-log",
    "self-test",
    "edit-config",
    "open-link",
}
SHELL_ACTIONS = {
    "navigate",
    "search",
    "query-changed",
    "confirm",
    "close",
    "dismiss-notification",
}
BROWSER_DEPENDENCY = re.compile(
    r"^(?:electron|chromium|tauri|wry|webview2|webkit2gtk|cef)(?:-|$)", re.I
)
DOCS_WEBVIEW_BINDINGS = {"webview2-com", "webview2-com-macros", "webview2-com-sys"}


def source(path: str, errors: list[str]) -> str:
    try:
        return (ROOT / path).read_text(encoding="utf-8")
    except (OSError, UnicodeError) as error:
        errors.append(f"Cannot read {path}: {error}")
        return ""


def archive_source(path: str, errors: list[str]) -> str:
    """Read the Electron baseline from the archive branch, not the Rust tree."""
    for ref in BASELINE_REFS:
        try:
            result = subprocess.run(
                ["git", "-C", str(ROOT), "show", f"{ref}:{path}"],
                check=True,
                capture_output=True,
                text=True,
                encoding="utf-8",
            )
            return result.stdout
        except FileNotFoundError as error:
            errors.append(f"Cannot run git: {error}")
            return ""
        except subprocess.CalledProcessError:
            continue
    errors.append(
        f"Cannot read {path} from {', '.join(BASELINE_REFS)}; fetch "
        "archive/electron-20261206 (for a single-branch shallow clone: "
        "git fetch origin archive/electron-20261206:"
        "refs/remotes/origin/archive/electron-20261206)"
    )
    return ""


def require_names(
    expected: set[str], actual: set[str], label: str, errors: list[str]
) -> None:
    missing = expected.difference(actual)
    if missing:
        errors.append(f"{label}: missing {', '.join(sorted(missing))}")


def check_cargo_lock(errors: list[str]) -> None:
    lock = source("rust/Cargo.lock", errors)
    if not lock:
        return
    try:
        packages = {package["name"] for package in tomllib.loads(lock)["package"]}
    except (KeyError, tomllib.TOMLDecodeError) as error:
        errors.append(f"Cannot parse rust/Cargo.lock: {error}")
        return
    browser_packages = sorted(
        name
        for name in packages - DOCS_WEBVIEW_BINDINGS
        if BROWSER_DEPENDENCY.match(name)
    )
    if browser_packages:
        errors.append(f"Browser runtime crates in the lockfile: {', '.join(browser_packages)}")
    require_names({"slint"}, packages, "Native runtime", errors)


def read_visual_fixtures(errors: list[str]) -> dict[str, dict]:
    path = "rust/visual/fixtures.json"
    raw_manifest = source(path, errors)
    if not raw_manifest:
        return {}
    try:
        manifest = json.loads(raw_manifest)
        defaults, cases = manifest["defaults"], manifest["cases"]
        if not isinstance(defaults, dict) or not isinstance(cases, list):
            raise TypeError("defaults must be an object and cases must be an array")
        fixtures = {}
        for case in cases:
            fixture_id, state = case["id"], case["state"]
            if not isinstance(fixture_id, str) or not isinstance(state, dict):
                raise TypeError("each case needs a string id and a state object")
            if fixture_id in fixtures:
                errors.append(f"Duplicate visual fixture id: {fixture_id}")
            fixtures[fixture_id] = defaults | state
        return fixtures
    except (KeyError, TypeError, json.JSONDecodeError) as error:
        errors.append(f"Cannot parse {path}: {error}")
        return {}


def check_actions(slint: str, shell: str, pages: str, errors: list[str]) -> int:
    # Forwarded callbacks preserve the name they receive from a child component.
    slint = re.sub(
        r'\baction\((\w+),\s*(\w+)\)\s*=>\s*\{\s*root\.action\(\1,\s*\2\);\s*\}',
        "",
        slint,
    )
    emitted = set()
    for expression in re.findall(r'\broot\.action\(\s*([^,\n]+),', slint):
        quoted = re.fullmatch(r'"([\w-]+)"', expression.strip())
        if quoted:
            emitted.add(quoted[1])
        elif expression.strip() == "tool.id":
            tools = re.search(
                r'for tool in \[(?P<items>.*?)\]\s*:\s*PageButton\s*\{.*?root\.action\(tool\.id,',
                pages,
                re.S,
            )
            tool_ids = set(re.findall(r'\bid:\s*"([\w-]+)"', tools["items"])) if tools else set()
            if not tool_ids:
                errors.append("Could not resolve dynamic Settings tool action IDs")
            emitted.update(tool_ids)
        else:
            errors.append(f"Unaudited dynamic Slint action ID: {expression.strip()}")

    controller = source("rust/src/controller.rs", errors)
    dispatch = re.search(
        r'^    fn dispatch\([^\n]+\{\n(?P<indent> +)match action \{\n'
        r'(?P<arms>.*?)^(?P=indent)\}',
        controller,
        re.M | re.S,
    )
    handlers = set()
    if dispatch:
        arms = re.findall(
            rf'^{dispatch["indent"]}    ("[\w-]+"(?:\s*\|\s*"[\w-]+")*)'
            r'(?:[ \t]+if[^\n]+?)?\s*=>',
            dispatch["arms"],
            re.M,
        )
        handlers.update(re.findall(r'"([\w-]+)"', "\n".join(arms)))
    if not handlers:
        errors.append("Could not read the Rust controller's explicit action dispatch arms")
    entry_point = source("rust/src/main.rs", errors)
    if ".on_action(" not in entry_point:
        errors.append("Rust entry point does not bind the Slint action callback")
    if (
        not re.search(r"\broot\.rotate-wallpaper-left\(\s*root\.displayed-picture\s*\)", slint)
        or not re.search(r"\.on_rotate_wallpaper_left\(\s*rotate_wallpaper_left\s*\)", entry_point)
    ):
        errors.append("Wallpaper preview rotation does not reach its Rust image handler")
    rotate_forwarding = re.compile(
        r"\brotate-wallpaper-left\((\w+)\)\s*=>\s*\{\s*root\.rotate-wallpaper-left\(\1\)\s*\}"
    )
    for component, contents in (("AppWindow", shell), ("ContentPage", pages), ("SettingsPage", pages)):
        definition = re.search(
            rf"^(?:export )?component {component} inherits \w+ \{{(?P<body>.*?)^\}}",
            contents,
            re.M | re.S,
        )
        if not definition or not rotate_forwarding.search(definition["body"]):
            errors.append(f"{component} does not forward the wallpaper rotation callback")
    require_names(PAGE_ACTIONS | SHELL_ACTIONS, emitted, "Baseline Slint actions", errors)
    require_names(emitted, handlers, "Explicit Rust handlers for emitted Slint actions", errors)

    migration = source("docs/RUST-MIGRATION.md", errors)
    trace = migration.partition("\n## 界面动作追踪\n")[2].partition("\n## ")[0]
    action_cells = [row.split("|")[1] for row in trace.splitlines() if row.startswith("|")]
    documented = set(re.findall(r"`([\w-]+)`", "\n".join(action_cells)))
    require_names(emitted, documented, "Slint actions in the migration trace", errors)
    require_names(documented, emitted, "Migration trace actions emitted by Slint", errors)
    return len(emitted)


def main() -> int:
    errors: list[str] = []
    baseline = archive_source("src/view/page/page.tsx", errors)
    routes = set(re.findall(r"\bnavKey\s*==\s*'([^']+)'", baseline))
    require_names(BASELINE_ROUTES, routes, "Electron route inventory", errors)
    new_routes = routes.difference(BASELINE_ROUTES)
    if new_routes:
        errors.append(f"Unmapped Electron routes: {', '.join(sorted(new_routes))}")

    shell = source("rust/ui/main.slint", errors)
    shell_routes = set(re.findall(r'\broute\s*:\s*"(\w+)"', shell))
    shell_routes.update(re.findall(r'\baction\(\s*"navigate",\s*"(\w+)"', shell))
    require_names(routes, shell_routes, "Slint navigation routes", errors)

    slint_files = sorted((ROOT / "rust/ui").glob("*.slint"))
    slint_source = "\n".join(source(str(path.relative_to(ROOT)), errors) for path in slint_files)
    page_source = source("rust/ui/pages.slint", errors)
    shown_routes = set(re.findall(r'\bactive-page\s*==\s*"(\w+)"', page_source))
    require_names(routes, shown_routes, "Slint content routes", errors)
    action_count = check_actions(slint_source, shell, page_source, errors)

    check_cargo_lock(errors)
    fixtures = read_visual_fixtures(errors)
    shell_properties = set(
        re.findall(r'\b(?:in|in-out)\s+property\s*<[^>]+>\s*([\w-]+)', shell)
    )
    fixture_routes = set()
    for fixture_id, fixture in fixtures.items():
        require_names(
            set(fixture), shell_properties, f"Fixture {fixture_id} UI properties", errors
        )
        route = fixture.get("active-page", "Home")
        if isinstance(route, str) and route in routes:
            fixture_routes.add(route)
        else:
            errors.append(f"Unknown active-page in fixture {fixture_id}: {route!r}")
    require_names(routes, fixture_routes, "Visual fixture routes", errors)

    if errors:
        for error in errors:
            print(error, file=sys.stderr)
        return 1

    print(
        f"Checked {len(routes)} Electron routes, {action_count} explicitly handled Slint actions, "
        f"{len(fixtures)} visual fixtures, and the native Cargo lockfile."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
