"""用已安装的 Playwright CLI 检查实际发布产物。"""
import argparse
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import os
from pathlib import Path
import subprocess
from threading import Thread

ROOT = Path(__file__).resolve().parents[2]


def check(folder, channel, mobile):
    work = ROOT / "target/output/playwright"
    work.mkdir(parents=True, exist_ok=True)
    cli = os.environ.get("PWCLI")
    command = ["bash", cli] if cli else ["playwright-cli"]
    session = f"au-stability-{os.getpid()}"

    def run(*args):
        result = subprocess.run([*command, "--session", session, *args], cwd=work,
                                text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=90)
        print(result.stdout, flush=True)
        result.check_returncode()
        if "### Error" in result.stdout or (args[0] == "run-code" and "### Result" not in result.stdout):
            raise RuntimeError(f"{args[0]} 失败")

    with ThreadingHTTPServer(("127.0.0.1", 0), partial(SimpleHTTPRequestHandler, directory=str(folder))) as server:
        Thread(target=server.serve_forever, daemon=True).start()
        try:
            options = ["--mobile"] if mobile else []
            run("open", f"http://127.0.0.1:{server.server_port}/", "--browser", channel, *options)
            run("snapshot")
            scripts = ["mobile-smoke.js"] if mobile else [
                "worker-smoke.js", "input-smoke.js", "grid-smoke.js", "lifecycle-smoke.js", "surface-smoke.js"
            ]
            for script in scripts:
                run("run-code", "--filename", ROOT / "crates/web" / script)
        finally:
            server.shutdown()
            run("close")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--browser", default="chrome", choices=["chrome", "msedge", "firefox", "webkit"])
    parser.add_argument("--mobile", action="store_true", help="在移动设备上下文中测试实际触控序列")
    parser.add_argument("folder", type=Path, nargs="?", default=ROOT / "target/aureole-web")
    args = parser.parse_args()
    check(args.folder.resolve(), args.browser, args.mobile)
