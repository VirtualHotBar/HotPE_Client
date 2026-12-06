"""Prepare a copy of the legacy renderer with machine-changing actions blocked."""
import argparse
from pathlib import Path
import shutil

tool_dir = Path(__file__).resolve().parent
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--source", type=Path, required=True,
                    help="checkout of archive/electron-20261206 (legacy visual baseline)")
parser.add_argument("--work-dir", type=Path, required=True,
                    help="empty scratch directory outside the source checkout")
args = parser.parse_args()
source = args.source.resolve()
folder = args.work_dir.resolve()
if folder == source or source in folder.parents or folder in source.parents:
    parser.error("the fixture directory must be separate from the source checkout")
if not (source / "src/view/app.tsx").is_file():
    parser.error(
        "--source must be a checkout of archive/electron-20261206 "
        "(it does not contain src/view/app.tsx)"
    )
folder.mkdir(parents=True, exist_ok=True)
marker = folder / ".legacy-visual-fixtures"
if not marker.exists() and any(folder.iterdir()):
    parser.error("the fixture directory must be empty on first use")
marker.touch()
for name in ["package.json", "package-lock.json", "vite.config.mjs", "capture.py", "measure.py"]:
    shutil.copy2(tool_dir / name, folder / name)
view = folder / "view"
shutil.copytree(source / "src/view", view, dirs_exist_ok=True)

def write(relative, body):
    target = view / relative
    target.write_text(body.strip() + "\n")

write("services/config.ts", """
const params = new URLSearchParams(location.search);
const state = params.get("state") || "ready";
const showUpdate = params.get("update") === "client";
const usb = { diskIndex: 1, letter: "E:", isMove: true, version: "251001" };
const system = { diskIndex: 0, letter: "C:", isMove: false, version: "251001" };
const localSystem = params.get("system") === "installed";
const update = {
  id: "260304",
  name: "HotPE Client V0.4.260304",
  pushTime: "2026-03-04",
  body: "**本次更新**\\n\\n- 改进模块下载体验\\n- 修复进度状态显示",
  size: 12 * 1024 * 1024,
};
export const config = {
  state: { install: state, resUpdate: showUpdate ? "needUpdateClient" : "without", setupToSys: localSystem ? 251001 : "without" },
  environment: {
    ware: {
      disks: [{index:0,name:"System SSD",size:"256 GB",movable:false},{index:1,name:"Kingston DataTraveler",size:"32 GB",movable:true}],
      partitions: [{ diskIndex:0, letter:"C:" }, { diskIndex:1, letter:"E:" }],
    },
    HotPEDrive: { new: localSystem ? system : usb, all: [system, usb] }
  },
  resources: {
    pe: { current: state === "noDown" ? undefined : { id: 251209, fileName: "HotPE-x64.iso" } },
    client: showUpdate ? { update } : {}
  },
  notice: { show: false, type: "info", content: "" },
  download: { thread: 16 },
  setting: { pe: {bootWaitTime:3}, client: {themeMode:params.get("mode") || "dark"} }
};
export const roConfig = { clientVer: "V0.4.251209", id: "251209" };
export function saveConfig() {}
""")
write("utils/hardwareInfo.ts", "export function getHardwareInfo() { return {}; }")
write("utils/command.ts", 'export function runCmdSync() { throw new Error("Fixture cannot run commands"); }')
write("utils/utils.ts", """
export function takeLeftStr(str, sep) { return str.split(sep)[0]; }
export function formatSize(value) {
   if (value < 1024) return value + "B";
   if (value < 1024 ** 2) return (value / 1024).toFixed(2) + "KB";
   if (value < 1024 ** 3) return (value / 1024 ** 2).toFixed(2) + "MB";
   return (value / 1024 ** 3).toFixed(2) + "GB";
}
""")
write("controller/dlRes.ts", """
export function dlPERes() { throw new Error("Fixtures never download"); }
""")
write("controller/update.ts", """
export function updateDoneTip() {}
export function updateClient() { throw new Error("Fixtures never update"); }
""")
write("controller/init.ts", """
export async function updateState() {}
export async function initClient() {}
""")
write("controller/condition.ts", "export async function checkPEDrive() {}")
write("controller/Install/check.ts", """
export function getHotPEDriveVer(index) {
    return new URLSearchParams(location.search).get("usb") !== "new" && index === 1 ? "251001" : "";
}
""")
write("controller/Install/toSystem.ts", """
function blocked() { throw new Error("Fixtures never change the system"); }
export { blocked as installToSystem, blocked as uninstallToSystem, blocked as updatePEForSys };
""")
write("controller/Install/toUDisk.ts", r"""
import { Modal } from "@douyinfe/semi-ui";

// Reproduce the warning shown before the legacy disk operation.
function confirmDialog(content: string) {
  Modal.warning({ title: "请确认", content, onOk() {}, onCancel() {}, centered: true });
}

export function installToUDisk() {
  confirmDialog('由于制作启动U盘会格式化U盘，请备份好数据后再操作！建议暂时关闭杀软。\r\n' +
    '请选用质量较好的正品U盘，并将U盘插到主板USB接口上。\r\n\r\n' +
    '继续写入请点[确定]，点[取消]取消写入。\r\n');
}

export function UnInstallToUDisk() {
  confirmDialog('还原U盘将进行格式化，请备份好数据后再操作!建议暂时关闭杀软。\n\r' +
    '继续还原请点[确定]，点[取消]取消还原。\n\r');
}

export function updatePEForUDisk() { throw new Error("Fixtures never write to a disk"); }
""")
write("controller/Install/makeISO.ts", """
export function makeISOFile() { throw new Error("Fixtures never write ISO files"); }
""")
write("controller/hpm/checkHpmFiles.ts", """
import { HPMListLocal } from "../../services/hpm";
export async function checkHPMFiles() {}
export function isHPMHaveLocal(hpm) { return HPMListLocal.on.some((row) => row.fileName === hpm.fileName); }
""")
write("controller/hpm/hpmDl.ts", """
import { HPMDlList } from "../../services/hpm";
export function isHPMinDlList(hpm) { return HPMDlList.some((row) => row.HPMInfo.fileName === hpm.fileName); }
export function getHPMDlPercent(hpm) { return HPMDlList.find((row) => row.HPMInfo.fileName === hpm.fileName)?.dlInfo.percentage ?? -1; }
function blocked() { throw new Error("Fixtures never submit HPM commands"); }
export { blocked as newHPMDl, blocked as cancelDlTask };
""")
write("controller/hpm/setHpm.ts", """
function blocked() { throw new Error("Fixtures never modify HPM files"); }
export { blocked as delHPM, blocked as disableHPM, blocked as enableHPM };
""")
write("controller/setting/setting.ts", """
export async function checkPESetting() {}
function blocked() { throw new Error("Fixtures never save settings"); }
export { blocked as saveClientSetting, blocked as savePESetting };
""")
write("controller/test.ts", "export function AppTest() { throw new Error('Fixture test button has no machine access'); }")

write("fixture.tsx", """
import React from "react";
import { createRoot } from "react-dom/client";
import "./index.css";
import App from "./app";
import { HPMListLocal, HPMDlList, setHPMListOnline } from "./services/hpm";

const version = "1.0";
const maker = "HotPE";
const size = 1024 * 1024;
const moduleInfo = [
  { name: "磁盘工具", fileName: "DiskTool.HPM", version, maker, size, description: "磁盘维护工具" },
  { name: "文件归档", fileName: "Archive.HPM", version, maker, size, description: "压缩文件解包工具" },
  { name: "系统诊断", fileName: "Diag.HPM", version, maker, size, description: "检查系统运行状态" },
  { name: "图像查看器", fileName: "View.HPM", version, maker, size, description: "快速预览图像" },
];
if (new URLSearchParams(location.search).get("hpm") === "long-preinstall") {
  moduleInfo[0].name = "Windows 系统磁盘管理、引导修复、数据迁移与驱动诊断工具套件（专业维护版）";
  moduleInfo[0].description = "[PreInstall] 磁盘维护工具";
}
setHPMListOnline([
  { class: "推荐", list: moduleInfo },
  { class: "磁盘工具", list: [moduleInfo[0]] },
  { class: "文件工具", list: [moduleInfo[1], moduleInfo[3]] },
  { class: "系统维护", list: [moduleInfo[2]] },
]);
HPMListLocal.on.push(moduleInfo[0]);
HPMListLocal.off.push({ ...moduleInfo[1], fileName: moduleInfo[1].fileName + ".off" });
HPMDlList.push(
  { HPMInfo:moduleInfo[2], dlInfo:{state:"doing",percentage:30,speed:"2MB/s",remainder:"4s",newSize:"0.3 MB",size:"1 MB"} },
  { HPMInfo:moduleInfo[3], dlInfo:{state:"error",percentage:-1,message:"连接超时"} }
);

const mode = new URLSearchParams(location.search).get("mode") || "dark";
document.body.setAttribute("theme-mode", mode);
createRoot(document.getElementById("app")!).render(<App />);
""")
write("index.html", """
<!doctype html>
<html lang="en" style="height:100%">
<head><meta charset="utf-8"><title>HotPE fixture</title></head>
<body style="margin:0;height:100%">
<div id="app" style="margin:0;height:100%"></div>
<script>
  window.require = (module) => {
    if (module !== "electron") throw new Error("Unexpected native module: " + module);
    const blocked = () => { throw new Error("Fixture does not invoke electron commands"); };
    return {
      shell: { openExternal: blocked },
      ipcRenderer: { send: blocked, sendSync: blocked }
    };
  };
</script>
<script type="module" src="/fixture.tsx"></script>
</body></html>
""")


(view / "stubs").mkdir(exist_ok=True)
write("stubs/electron.js", """
function blocked() { throw new Error("Visual fixtures do not invoke Electron"); }
export const shell = { openExternal: blocked };
export const ipcRenderer = { send: blocked, sendSync: blocked };
""")
print(f"Prepared offline fixture sources in {folder}")
