"""Render the native AppWindow in deterministic states at Linux test DPIs."""

import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile


def image_size(path):
    with path.open("rb") as image:
        signature, chunk_size, chunk, width, height = struct.unpack(">8sI4sII", image.read(24))
    if signature != b"\x89PNG\r\n\x1a\n" or chunk_size != 13 or chunk != b"IHDR":
        raise ValueError(f"Invalid PNG from Slint: {path}")
    return width, height


def slint_value(value):
    if isinstance(value, list):
        return "[" + ", ".join(slint_value(item) for item in value) + "]"
    if isinstance(value, dict):
        fields = ", ".join(f"{key}: {slint_value(item)}" for key, item in value.items())
        return "{ " + fields + " }"
    return json.dumps(value, ensure_ascii=False)


def main(viewer, output):
    folder = Path(__file__).resolve().parent
    fixtures = json.loads((folder / "fixtures.json").read_text(encoding="utf-8"))
    source = folder.parent / "ui" / "main.slint"
    output = Path(output).resolve()
    output.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    for name in ("DISPLAY", "WAYLAND_DISPLAY", "SLINT_BACKEND"):
        env.pop(name, None)
    subprocess.run([viewer, "--check", str(source)], env=env, check=True)
    with tempfile.TemporaryDirectory(dir=output) as temp:
        fixture_file = Path(temp) / "state.json"
        for case in fixtures["cases"]:
            state = fixtures["defaults"] | case["state"]
            render_source = source
            data_args = ["--load-data", str(fixture_file)]
            if "dialog-notes" in state:
                # The viewer's JSON data cannot initialize a styled-text property.
                markdown = slint_value(state.pop("dialog-notes"))
                bindings = "".join(f"    {key}: {slint_value(value)};\n" for key, value in state.items())
                render_source = Path(temp) / "update-fixture.slint"
                render_source.write_text(
                    f"import {{ AppWindow }} from {slint_value(source.as_posix())};\n"
                    "export component UpdateFixture inherits AppWindow {\n"
                    f"{bindings}"
                    f"    dialog-notes: @markdown({markdown});\n"
                    "}\n",
                    encoding="utf-8",
                )
                data_args = []
            else:
                fixture_file.write_text(json.dumps(state, ensure_ascii=False), encoding="utf-8")
            for scale in case.get("scales", ["1", "1.25"]):
                width, height = case.get("size", [900, 640])
                screenshot = output / f"{case['id']}-{scale}.png"
                subprocess.run(
                    [
                        viewer, "--size", f"{width}x{height}",
                        *data_args, "--screenshot", str(screenshot), str(render_source),
                    ],
                    env=env | {"SLINT_SCALE_FACTOR": scale},
                    check=True,
                )
                expected = int(width * float(scale)), int(height * float(scale))
                actual = image_size(screenshot)
                if actual != expected:
                    raise RuntimeError(f"{screenshot.name}: {actual} != {expected}")
    print(f"Rendered {len(fixtures['cases'])} application states.")


if __name__ == "__main__":
    main(*sys.argv[1:])
