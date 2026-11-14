#!/usr/bin/env python3
"""End-to-end tests: drive the real Light window with JSON scripts (see apps/light/src/script.rs).

Usage: python tests/run_e2e.py [--release] [name-substring ...]
Each tests/e2e/*.json script runs in a fresh fixture project with an isolated config directory.
Screenshots (taken by the app itself, never of the desktop) are written to target/e2e-shots/.
"""
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import stat
import tempfile
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "tests"))
import fake_ai
import fake_github
import fake_http
PROFILE = "release" if "--release" in sys.argv else "debug"
EXE = pathlib.Path(os.environ["LIGHT_E2E_EXE"]) if os.environ.get("LIGHT_E2E_EXE") else ROOT / "target" / PROFILE / ("light.exe" if os.name == "nt" else "light")
CLI = ROOT / "target" / PROFILE / ("light-cli.exe" if os.name == "nt" else "light-cli")
SHOTS = ROOT / "target" / "e2e-shots"

FIXTURE_FILES = {
    "src/scratch.lisp": "",
    "src/hello.lisp": '(format t "Hi from run~%")\n',
    "src/warn.lisp": '(defun f (x)\n  (+ x "a"))\n\n(defun g ()\n  (missing-function 1))\n',
    "src/nav.lisp": "(defun alpha (x)\n  (* x 2))\n\n(defun beta (y)\n  (alpha y))\n",
    "src/messy.lisp": "(defun f (x)\n(let ((a 1)\n(b 2))\n(+ a b x)))\n",
    "src/bad.lisp": "(defun broken (x\n  (+ x 1)\n",
    "src/skip.fasl": "compiled",
    "build/out.txt": "generated",
    "scripts/demo.als": "# demo script\necho step-one\ncd src\necho in-src\n-git definitely-not-a-command\n@echo quiet-step\necho after-ignored\n",
    "scripts/fail.als": "echo before-failure\ngit definitely-not-a-command\necho must-not-run\n",
}


def fwd(p):
    return str(p).replace("\\", "/")


def make_fixture(tmp):
    r = subprocess.run([str(CLI), "new-project", str(tmp), "demo"], capture_output=True, text=True)
    if r.returncode != 0:
        raise SystemExit(f"cannot create fixture: {r.stderr}")
    proj = tmp / "demo"
    for rel, content in FIXTURE_FILES.items():
        (proj / rel).parent.mkdir(parents=True, exist_ok=True)
        (proj / rel).write_text(content, encoding="utf-8")
    # every fixture is a git repository with one commit, so Git features have something to show
    def git(*args):
        subprocess.run(["git", "-c", "commit.gpgsign=false", *args], cwd=proj, capture_output=True, check=True)
    (proj / ".gitignore").write_text("*.fasl\n/build/\n", encoding="utf-8")
    git("init", "-q", "-b", "main")
    git("config", "user.email", "e2e@example.com")
    git("config", "user.name", "E2E")
    git("config", "core.autocrlf", "false")
    git("add", "-A")
    git("commit", "-q", "-m", "initial commit")
    return proj


def screen_fits_window():
    """Can a maximised window of this desktop hold the 1280x800 window the scripts are written for?"""
    if os.name != "nt":
        return True
    import ctypes
    metrics = ctypes.windll.user32.GetSystemMetrics
    return metrics(16) >= 1280 and metrics(17) >= 800  # SM_CXFULLSCREEN, SM_CYFULLSCREEN


def run_one(script_path):
    name = script_path.stem
    tmp = pathlib.Path(tempfile.mkdtemp(prefix=f"light-e2e-{name}-"))
    if os.name == "nt" and os.environ.get("LIGHT_E2E_SHORT_PATHS"):
        # Exercise the 8.3 aliases used by Windows CI and percent-encoded Node file URLs.
        import ctypes
        short = ctypes.create_unicode_buffer(32768)
        if not ctypes.windll.kernel32.GetShortPathNameW(str(tmp), short, len(short)):
            raise OSError("cannot resolve the Windows short path for the fixture")
        tmp = pathlib.Path(short.value)
    # set before anything can return: the cleanup below stops it
    github = None
    http_server = None
    ai_server = None
    try:
        proj = make_fixture(tmp)
        if "@path_completion" in script_path.read_text(encoding="utf-8"):
            (proj / "My Projects").mkdir()
        if "@cyrillic_folder" in script_path.read_text(encoding="utf-8"):
            # a non-ASCII folder name: the explorer of the project must list and show it (the address
            # bytes of such a name once crashed the Open Project dialog, see wsl.rs strip_prefix_ci)
            (proj / "Музыка").mkdir()
            (proj / "Музыка" / "читай.txt").write_text("привет\n", encoding="utf-8")
        if "@file_icons" in script_path.read_text(encoding="utf-8"):
            icons = proj / "icons"
            icons.mkdir()
            for filename in ["a.lsp","b.cpp","c.py","d.asm","e.html","f.css","g.md","h.rst","Dockerfile","i.js","Makefile","j.jsonc","k.toml","l.yaml","m.ini",".env.local","n.http"]:
                (icons / filename).write_text("# file icon sample\n",encoding="utf-8")
        text = script_path.read_text(encoding="utf-8")
        if "@http_server" in text:
            http_server = fake_http.Server().start()
            text = text.replace("${HTTP}", http_server.url)
        if "@ai_local" in text:
            # the whole local-AI flow against a fixture catalog: a tiny "engine" (a script that speaks like
            # llama-server) and a tiny "model", both checked against pinned hashes, served as file:// URLs
            import hashlib, zipfile
            fixture = tmp / "ai-fixture"
            fixture.mkdir(exist_ok=True)
            py = sys.executable.replace("\\", "/")
            (fixture / "fake_engine.py").write_text((ROOT / "tests" / "fake_engine.py").read_text(encoding="utf-8"), encoding="utf-8")
            crlf = chr(13) + chr(10)
            (fixture / "llama-server.cmd").write_text(crlf.join(["@echo off", '"' + py + '" "%~dp0fake_engine.py" %*', ""]), encoding="utf-8")
            engine_zip = fixture / "engine.zip"
            with zipfile.ZipFile(engine_zip, "w") as z:
                for fn in ("llama-server.cmd", "fake_engine.py"):
                    z.write(fixture / fn, fn)
            model = fixture / "model.bin"
            model.write_bytes(bytes(range(256)) * 4)
            catalog = {
                "version": 1,
                "engine_version": "b-test",
                "engine_license": "MIT",
                "engine_homepage": "https://example.org/engine",
                "engines": {"win-x64": {"url": engine_zip.as_uri(), "size": engine_zip.stat().st_size, "sha256": hashlib.sha256(engine_zip.read_bytes()).hexdigest()},
                            "linux-x64": {"url": engine_zip.as_uri(), "size": engine_zip.stat().st_size, "sha256": hashlib.sha256(engine_zip.read_bytes()).hexdigest()},
                            "macos-arm64": {"url": engine_zip.as_uri(), "size": engine_zip.stat().st_size, "sha256": hashlib.sha256(engine_zip.read_bytes()).hexdigest()}},
                "models": [{"id": "test-coder", "name": "Test Coder", "params": "0.1B", "quant": "Q0", "license": "MIT", "homepage": "https://example.org/model",
                            "file": {"url": model.as_uri(), "size": model.stat().st_size, "sha256": hashlib.sha256(model.read_bytes()).hexdigest()}}],
            }
            cfg = tmp / "cfg"
            cfg.mkdir(exist_ok=True)
            (cfg / "ai-catalog.json").write_text(json.dumps(catalog), encoding="utf-8")
            (cfg / "settings.json").write_text(json.dumps({"ai_completion": {"enabled": True, "local": True, "model": "test-coder"}}), encoding="utf-8")
            ai_dir = tmp / "ai"
            ai_dir.mkdir(exist_ok=True)
            text = text.replace("${AIDIR}", fwd(ai_dir))
        if "@ai_server" in text:
            # the mock of a completion-model server: ${AI} is its base address, and what the IDE
            # actually asked is left in ai-request.json for the script's file checks
            ai_server = fake_ai.Server().start(tmp / "cfg" / "ai-request.json")
            config = tmp / "cfg"
            config.mkdir(exist_ok=True)
            (config / "settings.json").write_text(json.dumps({"ai_completion": {"enabled": True, "mode": "Fim", "endpoint": ai_server.url, "model": "test-model"}}), encoding="utf-8")
            text = text.replace("${AI}", ai_server.url)
        text = text.replace("${GH_TOKEN}", fake_github.FAKE_TOKEN).replace("${PROJ}", fwd(proj)).replace("${SHOTS}", fwd(SHOTS)).replace("${NAME}", name).replace("${CFG}", fwd(tmp / "cfg")).replace("${SEP}", "\\\\" if os.name == "nt" else "/")
        if "@real_ai" in text:
            # the real catalog: the suggestions on, the local server wanted, its model named
            cfg = tmp / "cfg"
            cfg.mkdir(exist_ok=True)
            (cfg / "settings.json").write_text(json.dumps({"ai_completion": {"enabled": True, "local": True, "model": "qwen2.5-coder-3b"}}), encoding="utf-8")
        if "@real_ai" in text and not os.environ.get("LIGHT_E2E_REAL_AI"):
            # the real catalog downloads gigabytes and needs a GPU: only run when it is asked for
            return name, True, "skipped: LIGHT_E2E_REAL_AI is not set", 0.0
        if "@needs_python" in text and not (shutil.which("py") or shutil.which("python3")):
            # a real interpreter is what the script checks files with
            return name, True, "skipped: no Python on this machine", 0.0
        runners = os.environ.get("LIGHT_E2E_NODE_MODULES", "")
        if "@test_runners" in text and not (runners and (pathlib.Path(runners) / "vitest").is_dir() and (pathlib.Path(runners) / "jest").is_dir()):
            # Vitest and Jest are not downloaded by the tests: LIGHT_E2E_NODE_MODULES names a node_modules that has them
            return name, True, "skipped: LIGHT_E2E_NODE_MODULES has no vitest and jest", 0.0
        if "@full_window" in text and not screen_fits_window():
            # its clicks are at places of the 1280x800 window, which a smaller screen shrinks (a CI runner has 1024x768)
            return name, True, "skipped: the screen is smaller than the 1280x800 window", 0.0
        script = tmp / "script.json"
        script.write_text(text, encoding="utf-8")
        json.loads(text)  # validate
        if "@javascript" in text:
            web = proj / "web"
            web.mkdir(exist_ok=True)
            (web / "main.mjs").write_text('export const double = (x) => x * 2;\nconsole.log("javascript module ready", double(3));\n', encoding="utf-8")
            (web / "package.json").write_text(json.dumps({"name": "light-test", "private": True, "type": "module", "scripts": {"test": "node main.mjs", "build": "node main.mjs"}}), encoding="utf-8")
        if "@merge_conflict" in text:
            # `feature` and `main` changed the same lines of two files since they parted
            def git(*args):
                subprocess.run(["git", "-c", "commit.gpgsign=false", *args], cwd=proj, capture_output=True, check=True)
            (proj / "notes").mkdir(exist_ok=True)
            (proj / "notes/whole.txt").write_text("title\nbase line\nend\n", encoding="utf-8")
            (proj / "notes/parts.txt").write_text("alpha\nfirst = base\nm1\nm2\nm3\nm4\nm5\nm6\nsecond = base\nomega\n", encoding="utf-8")
            git("add", "-A")
            git("commit", "-q", "-m", "notes")
            git("checkout", "-q", "-b", "feature")
            (proj / "notes/whole.txt").write_text("title\nfeature line\nend\n", encoding="utf-8")
            (proj / "notes/parts.txt").write_text("alpha\nfirst = feature\nm1\nm2\nm3\nm4\nm5\nm6\nsecond = feature\nomega\n", encoding="utf-8")
            git("commit", "-q", "-am", "feature work")
            git("checkout", "-q", "main")
            (proj / "notes/whole.txt").write_text("title\nmain line\nend\n", encoding="utf-8")
            (proj / "notes/parts.txt").write_text("alpha\nfirst = main\nm1\nm2\nm3\nm4\nm5\nm6\nsecond = main\nomega\n", encoding="utf-8")
            git("commit", "-q", "-am", "main work")
        if "@test_runners" in text:
            # a Vitest package and a Jest package, both using the node_modules the environment names
            for kind in ("vitest", "jest"):
                pkg = proj / kind
                pkg.mkdir(exist_ok=True)
                (pkg / "package.json").write_text(json.dumps({"name": f"light-{kind}", "private": True, "devDependencies": {kind: "*"}}), encoding="utf-8")
                if os.name == "nt":
                    subprocess.run(["cmd", "/c", "mklink", "/J", str(pkg / "node_modules"), str(pathlib.Path(runners))], capture_output=True, check=True)
                else:
                    os.symlink(runners, pkg / "node_modules", target_is_directory=True)
        if "@fake_clangd" in text:
            # C files, and a fake clangd on PATH (tests/fake_lsp.py) in place of a real one
            (proj / "csrc").mkdir(exist_ok=True)
            (proj / "csrc" / "util.h").write_text("#ifndef UTIL_H\n#define UTIL_H\nint add(int a, int b);\n#endif\n", encoding="utf-8")
            (proj / "csrc" / "util.c").write_text('#include "util.h"\nint add(int a, int b) { return a + b; }\n', encoding="utf-8")
            (proj / "csrc" / "main.c").write_text('#include "util.h"\nconst char *s = "привет"; int x = add(1, 2);\nint main(void) {\n  return add(x, 3);\n}\n', encoding="utf-8")
            commands = tmp / "fake-lsp"
            commands.mkdir()
            if os.name == "nt":
                (commands / "clangd.cmd").write_text(f'@echo off\r\n"{sys.executable}" "{ROOT / "tests/fake_lsp.py"}" %*\r\n', encoding="utf-8")
            else:
                import shlex
                wrapper = commands / "clangd"
                wrapper.write_text(f'#!/bin/sh\nexec {shlex.quote(sys.executable)} {shlex.quote(str(ROOT / "tests/fake_lsp.py"))} "$@"\n', encoding="utf-8")
                wrapper.chmod(0o755)
            # The public catalog can lag the client. Keep these tests usable
            # with an older snapshot, without modifying that verified registry.
            manifest = json.loads((ROOT / "registry/modules/c-cpp/module.json").read_text(encoding="utf-8"))
            if "@modules c-cpp" in text and not manifest.get("lsp"):
                manifest["lsp"] = [{"languages": ["c", "cpp"], "name": "clangd", "command": "clangd"}]
                module = tmp / "cfg/modules/c-cpp"
                module.mkdir(parents=True)
                (module / "module.json").write_text(json.dumps(manifest), encoding="utf-8")
        if "@two_servers" in text:
            # a module whose languages have a server that is not installed first, then (for one of them) the fake one
            (proj / "alt").mkdir(exist_ok=True)
            (proj / "alt" / "demo.zc").write_text("int f(void) { return 1; }\n", encoding="utf-8")
            (proj / "alt" / "only.zd").write_text("int g(void) { return 2; }\n", encoding="utf-8")
            alt = tmp / "cfg" / "modules" / "alt"
            alt.mkdir(parents=True)
            grammar = [{"match": r"\bint\b", "class": "keyword"}]
            (alt / "module.json").write_text(json.dumps({
                "id": "alt", "name": "Alternatives", "version": "1.0.0", "category": "Languages", "summary": "two servers",
                "languages": [{"id": "zc", "name": "ZC", "extensions": ["zc"], "grammar": grammar}, {"id": "zd", "name": "ZD", "extensions": ["zd"], "grammar": grammar}],
                "lsp": [{"languages": ["zc", "zd"], "name": "nowhere-lsp", "command": "nowhere-lsp-not-installed --stdio", "program": "nowhere-lsp"},
                        {"languages": ["zc"], "name": "clangd", "command": "clangd"}],
            }), encoding="utf-8")
        if "@managed_server" in text:
            # a module whose servers Light installs: one is installed already (the fake server, in Light's folder of
            # servers), the other is not, and its download cannot work (nothing listens on that port)
            (proj / "alt2").mkdir(exist_ok=True)
            (proj / "alt2" / "demo.zm").write_text("int f(void) { return 1; }\n", encoding="utf-8")
            (proj / "alt2" / "demo.zn").write_text("int g(void) { return 2; }\n", encoding="utf-8")
            platforms = ["linux-x64", "linux-arm64", "darwin-x64", "darwin-arm64", "win-x64", "win-arm64"]
            recipe = lambda name: {"version": "1.0.0", "source": "nowhere", "size": 1000, "archives": {p: {"url": f"https://127.0.0.1:9/{name}.tar.gz", "sha256": "0" * 64, "size": 1000, "bin": ""} for p in platforms}}
            grammar = [{"match": r"\bint\b", "class": "keyword"}]
            mng = tmp / "cfg" / "modules" / "mng"
            mng.mkdir(parents=True)
            (mng / "module.json").write_text(json.dumps({
                "id": "mng", "name": "Managed", "version": "1.0.0", "category": "Languages", "summary": "servers Light installs",
                "languages": [{"id": "zm", "name": "ZM", "extensions": ["zm"], "grammar": grammar}, {"id": "zn", "name": "ZN", "extensions": ["zn"], "grammar": grammar}],
                "lsp": [{"languages": ["zm"], "name": "fakesrv", "command": "fakesrv", "install": recipe("fakesrv")},
                        {"languages": ["zn"], "name": "fresh-srv", "command": "fresh-srv", "install": recipe("fresh-srv")}],
            }), encoding="utf-8")
            home = tmp / "servers" / "fakesrv-1.0.0"
            home.mkdir(parents=True)
            if os.name == "nt":
                (home / "fakesrv.cmd").write_text(f'@echo off\r\n"{sys.executable}" "{ROOT / "tests/fake_lsp.py"}" %*\r\n', encoding="utf-8")
            else:
                import shlex
                (home / "fakesrv").write_text(f'#!/bin/sh\nexec {shlex.quote(sys.executable)} {shlex.quote(str(ROOT / "tests/fake_lsp.py"))} "$@"\n', encoding="utf-8")
                (home / "fakesrv").chmod(0o755)
            (home / ".light-installed").write_text("fakesrv 1.0.0", encoding="utf-8")
        if "@docker_module" in text:
            (proj / "Dockerfile").write_text("FROM busybox AS base\nWORKDIR /app\nCMD [\"echo\", \"fixture\"]\n", encoding="utf-8")
            (proj / "compose.yaml").write_text("services:\n  web:\n    image: busybox\n    command: [echo, fixture]\n", encoding="utf-8")
        if "@os_project" in text:
            # a small kernel-like project: a makefile, C and assembly, built in Linux
            files = {
                "makefile": "SUBDIRS = portable\nall: bin/kernel\nbin/kernel: $(SUBDIRS)\n\tld -m elf_i386 -o bin/kernel portable/*.o\n$(SUBDIRS):\n\t$(MAKE) -C $@\nrun: bin/kernel\n\tqemu-system-i386 -kernel bin/kernel\nclean:\n\trm -f bin/kernel portable/*.o\n",
                "portable/eval.c": "#include <stdio.h>\nint eval(int a) { // a comment; with a semicolon (and a paren\n    return x + a;\n}\n",
                "x86/boot.asm": "section .text ; entry\nglobal start\nstart:\n    mov eax, 0x10\n",
            }
            for rel, content in files.items():
                (proj / rel).parent.mkdir(parents=True, exist_ok=True)
                (proj / rel).write_bytes(content.encode("utf-8"))
            subprocess.run(["git", "-c", "commit.gpgsign=false", "add", "-A"], cwd=proj, capture_output=True, check=True)
            subprocess.run(["git", "-c", "commit.gpgsign=false", "commit", "-q", "-m", "kernel"], cwd=proj, capture_output=True, check=True)
        if "@polyglot" in text:
            # files of several languages, for the modules that bring them
            files = {
                "tools/demo.py": "def greet(name):\n    return f\"hi {name}\"  # greet\n",
                "docs/notes.md": "# Notes\n\nSome **bold** text.\n",
                "docs/index.rst": "Title\n=====\n\nText.\n",
                "native/main.c": "#include <stdio.h>\nint main(void) { return 0; }\n",
                "native/boot.asm": "section .text\n_start:\n    mov eax, 1\n",
            }
            for rel, content in files.items():
                (proj / rel).parent.mkdir(parents=True, exist_ok=True)
                (proj / rel).write_bytes(content.encode("utf-8"))
            subprocess.run(["git", "-c", "commit.gpgsign=false", "add", "-A"], cwd=proj, capture_output=True, check=True)
            subprocess.run(["git", "-c", "commit.gpgsign=false", "commit", "-q", "-m", "polyglot"], cwd=proj, capture_output=True, check=True)
        if "@markup" in text:
            # Markdown and reStructuredText documents with everything a preview shows, and a picture next to them
            site = proj / "site"
            site.mkdir(exist_ok=True)
            for f in (ROOT / "tests" / "fixtures" / "markup").iterdir():
                shutil.copy2(f, site / f.name)
            subprocess.run(["git", "-c", "commit.gpgsign=false", "add", "-A"], cwd=proj, capture_output=True, check=True)
            subprocess.run(["git", "-c", "commit.gpgsign=false", "commit", "-q", "-m", "markup"], cwd=proj, capture_output=True, check=True)
        if "@pictures" in text:
            # pictures of every kind the IDE shows (and two that are not what their names say), committed with the project
            media = proj / "media"
            media.mkdir(exist_ok=True)
            for f in (ROOT / "tests" / "fixtures" / "pictures").iterdir():
                shutil.copy2(f, media / f.name)
            subprocess.run(["git", "-c", "commit.gpgsign=false", "add", "-A"], cwd=proj, capture_output=True, check=True)
            subprocess.run(["git", "-c", "commit.gpgsign=false", "commit", "-q", "-m", "pictures"], cwd=proj, capture_output=True, check=True)
        if "@untracked_files" in text:
            # new files after the initial commit: two that .gitignore names (`*.fasl`, `/build/`) and one it does not
            for rel, content in {"src/generated.fasl": "compiled", "build/output.bin": "generated", "src/fresh.lisp": "(print 1)\n"}.items():
                (proj / rel).parent.mkdir(parents=True, exist_ok=True)
                (proj / rel).write_text(content, encoding="utf-8")
        if "@hover" in text:
            # documented functions in Lisp, Python and C, and a call of one of them from another file
            for f in (ROOT / "tests" / "fixtures" / "hover").rglob("*"):
                if f.is_file():
                    dest = proj / f.relative_to(ROOT / "tests" / "fixtures" / "hover")
                    dest.parent.mkdir(parents=True, exist_ok=True)
                    shutil.copy2(f, dest)
            subprocess.run(["git", "-c", "commit.gpgsign=false", "add", "-A"], cwd=proj, capture_output=True, check=True)
            subprocess.run(["git", "-c", "commit.gpgsign=false", "commit", "-q", "-m", "hover"], cwd=proj, capture_output=True, check=True)
        if "@echo_module" in text:
            # a module of its own with a run command that needs no tools: `echo`, on Windows and in the fake Linux alike
            files = {"tools/hello.zz": "say hello\n"}
            for rel, content in files.items():
                (proj / rel).parent.mkdir(parents=True, exist_ok=True)
                (proj / rel).write_bytes(content.encode("utf-8"))
            subprocess.run(["git", "-c", "commit.gpgsign=false", "add", "-A"], cwd=proj, capture_output=True, check=True)
            subprocess.run(["git", "-c", "commit.gpgsign=false", "commit", "-q", "-m", "echo"], cwd=proj, capture_output=True, check=True)
            echo = tmp / "cfg" / "modules" / "echo"
            echo.mkdir(parents=True)
            (echo / "module.json").write_text(json.dumps({
                "id": "echo", "name": "Echo", "version": "1.0.0", "category": "Languages", "summary": "a test language",
                "languages": [{"id": "echo", "name": "Echo", "extensions": ["zz"], "brackets": ["()"], "check": ["brackets"], "grammar": [{"match": r"\bhello\b", "class": "keyword"}]}],
                "run": [{"language": "echo", "name": "Say", "command": "echo ran {name} in {stem}"}],
                # a check that always finds the same problem: `echo` prints it the way a compiler would
                "check": [{"language": "echo", "name": "Demo", "command": "echo {name}:1:5: error: a demo problem", "pattern": r"^(?P<file>[^:\n]+):(?P<line>\d+):(?P<col>\d+): (?P<sev>\w+): (?P<msg>.*)$"}],
            }), encoding="utf-8")
        if "@linux_distro" in text:
            (tmp / "fake-wsl.json").write_text(json.dumps({"installed": True, "distros": {"Ubuntu-24.04": {"sbcl": False}}, "default": "Ubuntu-24.04"}), encoding="utf-8")
        if "@long_file" in text:
            # a long committed file, so the gutter, the overview and the scrollbar have something to show
            forms = [f"(defun fn-{i} (x)\n  \"Step {i}.\"\n  (let ((y (* x {i})))\n    (format t \"~a~%\" (+ y {i}))))\n" for i in range(1, 121)]
            (proj / "src" / "long.lisp").write_text("\n".join(forms), encoding="utf-8")
            subprocess.run(["git", "-c", "commit.gpgsign=false", "add", "-A"], cwd=proj, capture_output=True, check=True)
            subprocess.run(["git", "-c", "commit.gpgsign=false", "commit", "-q", "-m", "long file"], cwd=proj, capture_output=True, check=True)
        if "@branches" in text:
            # a history with branches, a merge and a tag, for the commit graph
            def g(*args):
                subprocess.run(["git", "-c", "commit.gpgsign=false", *args], cwd=proj, capture_output=True, check=True)

            g("checkout", "-q", "-b", "feature")
            (proj / "feature.txt").write_text("f1\n", encoding="utf-8")
            g("add", "-A")
            g("commit", "-q", "-m", "feature: first step")
            (proj / "feature.txt").write_text("f1\nf2\n", encoding="utf-8")
            g("commit", "-q", "-am", "feature: second step")
            g("checkout", "-q", "main")
            (proj / "main.txt").write_text("m1\n", encoding="utf-8")
            g("add", "-A")
            g("commit", "-q", "-m", "main: independent work")
            g("merge", "-q", "--no-ff", "feature", "-m", "Merge branch feature")
            g("tag", "v0.1")
            g("checkout", "-q", "-b", "hotfix", "HEAD~1")
            (proj / "fix.txt").write_text("x\n", encoding="utf-8")
            g("add", "-A")
            g("commit", "-q", "-m", "hotfix: patch")
            g("checkout", "-q", "main")
        if "@behind_remote" in text:
            # a remote the project follows, which another clone has pushed a new commit to
            def g(*args, cwd=proj):
                subprocess.run(["git", "-c", "commit.gpgsign=false", *args], cwd=cwd, capture_output=True, check=True)

            remote = tmp / "remote.git"
            g("clone", "-q", "--bare", str(proj), str(remote), cwd=tmp)
            g("remote", "add", "origin", fwd(remote))
            g("fetch", "-q", "origin")
            g("branch", "-q", "-u", "origin/main", "main")
            other = tmp / "other"
            g("clone", "-q", fwd(remote), str(other), cwd=tmp)
            for k, v in (("user.email", "other@example.com"), ("user.name", "Other"), ("core.autocrlf", "false")):
                g("config", k, v, cwd=other)
            (other / "news.txt").write_text("from the remote\n", encoding="utf-8")
            g("add", "-A", cwd=other)
            g("commit", "-q", "-m", "news from the remote", cwd=other)
            g("push", "-q", "origin", "main", cwd=other)
        if "@no_git" in text:
            def _unlock(func, path, exc):
                os.chmod(path, stat.S_IWRITE)
                func(path)

            shutil.rmtree(proj / ".git", onexc=_unlock)
        env = dict(os.environ, LIGHT_CONFIG_DIR=str(tmp / "cfg"))
        if "@ai_local" in text:
            env["LIGHT_AI_DIR"] = str(tmp / "ai")
            env["LIGHT_AI_CATALOG"] = str(tmp / "cfg" / "ai-catalog.json")
        if "@managed_server" in text:
            env["LIGHT_SERVERS_DIR"] = str(tmp / "servers")
        if "@fake_clangd" in text:
            env["PATH"] = str(tmp / "fake-lsp") + os.pathsep + env.get("PATH", "")
            env["LIGHT_FAKE_LSP_LOG"] = str(tmp / "fake-lsp.log")
            if "@fake_clangd_open_only" in text:
                env["LIGHT_FAKE_LSP_OPEN_ONLY"] = "1"
        else:
            # a clangd that happens to be installed must not change what the other scripts see
            env["LIGHT_LSP"] = "0"
        if "@docker_module" in text:
            import shlex
            commands = tmp / "fake-cli"
            commands.mkdir()
            if os.name == "nt":
                (commands / "docker.cmd").write_text(f'@echo off\r\n"{sys.executable}" "{ROOT / "tests/fake_docker.py"}" %*\r\n', encoding="utf-8")
            else:
                wrapper = commands / "docker"
                wrapper.write_text(f'#!/bin/sh\nexec {shlex.quote(sys.executable)} {shlex.quote(str(ROOT / "tests/fake_docker.py"))} "$@"\n', encoding="utf-8")
                wrapper.chmod(0o755)
            env["PATH"] = str(commands) + os.pathsep + env.get("PATH", "")
            env["LIGHT_FAKE_DOCKER_STATE"] = str(tmp / "fake-docker.json")
        # modules come from the registry of this repository; a script gets Lisp, plus what `@modules a,b` names (a kernel
        # project also C, assembler and make), and `@no_modules` starts with none
        env["LIGHT_REGISTRY"] = str(ROOT / "registry")
        preload = ["lisp"]
        tag = re.search(r"@modules ([\w,-]+)", text)
        if tag:
            preload += tag.group(1).split(",")
        if "@os_project" in text:
            preload += ["c-cpp", "assembler", "shell-make"]
        if "@no_modules" in text:
            preload = []
        if "@fake_clangd" in text and (tmp / "cfg/modules/c-cpp/module.json").is_file():
            preload = [id for id in preload if id != "c-cpp"]
        env["LIGHT_PRELOAD_MODULES"] = ",".join(dict.fromkeys(preload))
        # the tests never read the real GitHub login (gh / Git credential store) nor call api.github.com
        env["LIGHT_GITHUB_AUTODETECT"] = "0"
        env.pop("LIGHT_GITHUB_FAKE_TOKEN", None)
        if "github" in name:
            remotes = tmp / "remotes"
            paths = {
                "lisp-demo": fake_github.make_remote(remotes, "lisp-demo", {"src/main.lisp": "(defun hello () :from-github)\n", "README.md": "demo\n"}),
                "private-notes": fake_github.make_remote(remotes, "private-notes", {"notes.txt": "secret notes\n"}),
            }
            github = fake_github.Server(paths).start()
            env["LIGHT_GITHUB_API"] = github.url
            # a fake Git Credential Manager: the browser sign-in hangs (cancelled), fails, then works
            env["LIGHT_FAKE_GCM"] = str(ROOT / "tests" / "fake_gcm.py")
            env["LIGHT_FAKE_GCM_PYTHON"] = sys.executable
            env["LIGHT_FAKE_GCM_STATE"] = str(tmp / "fake-gcm.json")
            env["LIGHT_FAKE_GCM_MODES"] = "hang,fail,ok"
            env["LIGHT_FAKE_GCM_TOKEN"] = fake_github.FAKE_TOKEN
            if "saved" in name:
                # "a login that is already on this computer" without touching the real one
                env["LIGHT_GITHUB_FAKE_TOKEN"] = fake_github.FAKE_TOKEN
        # the tests never touch the real WSL: a fake stands in for wsl.exe (scripts named *wsl* start without WSL)
        env["LIGHT_FAKE_WSL"] = str(ROOT / "tests" / "fake_wsl.py")
        env["LIGHT_FAKE_WSL_PYTHON"] = sys.executable
        env["LIGHT_FAKE_WSL_STATE"] = str(tmp / "fake-wsl.json")
        env["LIGHT_FAKE_WSL_START"] = "absent" if "wsl" in name else "installed"
        if "@root_wsl_user" in text:
            env["LIGHT_FAKE_WSL_PROJECT_USER"] = "root"
        if shutil.which("sbcl"):
            env.setdefault("LIGHT_FAKE_WSL_SBCL", shutil.which("sbcl"))
        if os.environ.get("LIGHT_E2E_STRIP_SBCL"):
            # prove that the bundled SBCL is used: no system SBCL on PATH, no explicit override
            env.pop("LIGHT_SBCL", None)
            sep = os.pathsep
            env["PATH"] = sep.join(p for p in env.get("PATH", "").split(sep) if "sbcl" not in p.lower() and "steel bank" not in p.lower())
        t0 = time.time()
        launch = [str(EXE), "--script", str(script), "--size", os.environ.get("LIGHT_E2E_SIZE", "1280x800")]
        if "@restore_session" in text or "@restore_without_project" in text:
            config = tmp / "cfg"
            config.mkdir(exist_ok=True)
            if "@restore_without_project" in text:
                scratch = config / "scratches/scratch-1.txt"
                scratch.parent.mkdir()
                scratch.write_text("retained scratch without a project\n", encoding="utf-8")
                settings = {"open_files": [fwd(scratch)], "active_file": fwd(scratch), "modules_welcome_done": True}
            else:
                settings = {"last_project": fwd(proj), "recent_projects": [fwd(proj)], "open_files": [fwd(proj / "src/main.lisp"), fwd(proj / "src/nav.lisp")], "active_file": fwd(proj / "src/nav.lisp"), "modules_welcome_done": True}
            (config / "settings.json").write_text(json.dumps(settings), encoding="utf-8")
        else:
            launch.append("--no-restore")
        logs = ROOT / "target/e2e-logs"
        logs.mkdir(parents=True, exist_ok=True)
        log = logs / f"{name}.log"
        try:
            # A debugger can leave descendants holding inherited pipe handles after the IDE exits.
            # Log to a file so waiting for the IDE never waits for those unrelated pipe handles.
            # A real-catalog setup downloads gigabytes: it gets an hour.
            limit = 3600 if "@real_ai" in text else 600
            with log.open("w", encoding="utf-8") as stream:
                p = subprocess.run(launch, stdout=stream, stderr=subprocess.STDOUT, timeout=limit, env=env)
        except subprocess.TimeoutExpired:
            return name, False, f"TIMEOUT after {limit}s\n" + log.read_text(encoding="utf-8", errors="replace"), time.time() - t0
        out = log.read_text(encoding="utf-8", errors="replace")
        if os.environ.get("LIGHT_E2E_VERBOSE"):
            print(out)
        ok = p.returncode == 0 and "SCRIPT OK" in out
        return name, ok, out, time.time() - t0
    finally:
        if github is not None:
            github.stop()
        if http_server is not None:
            http_server.stop()
        if ai_server is not None:
            ai_server.stop()
        if os.environ.get("KEEP"):
            print(f"  kept fixture: {tmp}")
        else:
            shutil.rmtree(tmp, ignore_errors=True)


def main():
    # Windows CI can use a legacy stdout code page even though logs are UTF-8.
    sys.stdout.reconfigure(errors="backslashreplace")
    if not EXE.exists() or not CLI.exists():
        raise SystemExit(f"build first: cargo build{' --release' if PROFILE == 'release' else ''} -p light -p light-cli")
    SHOTS.mkdir(parents=True, exist_ok=True)
    filters = [a for a in sys.argv[1:] if not a.startswith("--")]
    scripts = sorted((ROOT / "tests" / "e2e").glob("*.json"))
    if filters:
        scripts = [s for s in scripts if any(f in s.stem for f in filters)]
    failed, skipped = [], []
    for s in scripts:
        name, ok, out, dt = run_one(s)
        if ok and out.startswith("skipped:"):
            skipped.append(name)
            print(f"SKIP  {name:<22} {out.removeprefix('skipped: ')}")
            continue
        print(f"{'PASS' if ok else 'FAIL'}  {name:<22} {dt:5.1f}s")
        if not ok:
            failed.append(name)
            for line in out.strip().splitlines():
                print("      " + line)
    print(f"\n{len(scripts) - len(failed) - len(skipped)}/{len(scripts)} e2e scripts passed" + (f", {len(skipped)} skipped" if skipped else ""))
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
