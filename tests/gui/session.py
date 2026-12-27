"""A private, invisible GNOME session with Seabag in it. Touches nothing of the real session."""
import json, os, re, shutil, signal, subprocess, tempfile, time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
APP = "io.github.hotamago.Seabag"
BUS = """<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN" \
"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig><type>session</type><keep_umask/><listen>unix:path={0}/{1}</listen><auth>EXTERNAL</auth>
<servicedir>{0}/{1}-services</servicedir>
<policy context="default"><allow send_destination="*" eavesdrop="true"/><allow eavesdrop="true"/><allow own="*"/>
</policy></busconfig>"""


class Failure(Exception):
    pass


class Session:
    def __init__(self, build="debug", size=(1280, 860), dark=False, language="", settings="", nautilus=False):
        self.build = ROOT / "target" / build
        self.size, self.dark, self.language, self.settings, self.nautilus = size, dark, language, settings, nautilus
        self.children = []

    def __enter__(self):
        self.dir = Path(tempfile.mkdtemp(prefix="seabag-test."))
        try:
            self._start()
        except BaseException:
            self.__exit__()
            raise
        return self

    def __exit__(self, *_):
        for child in reversed(self.children):
            if child.poll() is None:
                child.send_signal(signal.SIGCONT)
                child.terminate()
        for child in self.children:
            try:
                child.wait(8)
            except subprocess.TimeoutExpired:
                child.kill()
        # Programs that the shell or the bus started: only this session has this directory in its environment.
        key = f"XDG_RUNTIME_DIR={self.dir}/run".encode()
        for process in filter(str.isdigit, os.listdir("/proc")):
            try:
                if key in Path(f"/proc/{process}/environ").read_bytes().split(b"\0"):
                    os.kill(int(process), signal.SIGTERM)
            except OSError:
                pass
        shutil.rmtree(self.dir, ignore_errors=True)

    def _start(self):
        d = self.dir
        for sub in ("data/applications", "data/icons/hicolor/scalable/apps", "data/icons/hicolor/symbolic/apps",
                    "data/glib-2.0/schemas", "config/glib-2.0/settings", "run/bus-services", "run/system-bus-services",
                    "cache", "state", "bin", "home/Downloads", "home/Desktop"):
            (d / sub).mkdir(parents=True)
        (d / "run").chmod(0o700)
        for program in ("seabag", "seabag-gui"):
            (d / "bin" / program).symlink_to(self.build / program)
        shutil.copy(ROOT / f"data/{APP}.desktop", d / "data/applications")
        shutil.copy(ROOT / f"data/icons/{APP}.svg", d / "data/icons/hicolor/scalable/apps")
        shutil.copy(ROOT / f"data/icons/{APP}-symbolic.svg", d / "data/icons/hicolor/symbolic/apps")
        shutil.copy(ROOT / f"data/{APP}.gschema.xml", d / "data/glib-2.0/schemas")
        subprocess.run(["glib-compile-schemas", d / "data/glib-2.0/schemas"], check=True)
        subprocess.run(["update-desktop-database", "-q", d / "data/applications"], check=True)
        for catalog in (ROOT / "po").glob("*.po"):
            folder = d / "locale" / catalog.stem / "LC_MESSAGES"
            folder.mkdir(parents=True)
            subprocess.run(["msgfmt", "-o", folder / "seabag.mo", catalog], check=True)
        (d / "config/user-dirs.dirs").write_text(
            'XDG_DOWNLOAD_DIR="$HOME/Downloads"\nXDG_DESKTOP_DIR="$HOME/Desktop"\n')
        scheme = "prefer-dark" if self.dark else "default"
        (d / "config/glib-2.0/settings/keyfile").write_text(
            "[org/gnome/shell]\nwelcome-dialog-last-shown-version='999'\n\n"
            f"[org/gnome/desktop/interface]\nenable-hot-corners=false\nenable-animations=false\ncolor-scheme='{scheme}'\n\n"
            "[org/gnome/desktop/notifications]\nshow-banners=false\n\n"
            f"[io/github/hotamago/Seabag]\n{self.settings}\n")
        self.env = {
            "HOME": f"{d}/home", "USER": os.environ.get("USER", "user"), "PATH": f"{d}/bin:/usr/bin:/bin",
            # A language needs no installed locale, only one that is not C.
            "LANG": "en_US.UTF-8" if self.language else "C.UTF-8", "LANGUAGE": self.language,
            "XDG_RUNTIME_DIR": f"{d}/run", "XDG_CONFIG_HOME": f"{d}/config",
            "XDG_CACHE_HOME": f"{d}/cache", "XDG_DATA_HOME": f"{d}/data", "XDG_STATE_HOME": f"{d}/state",
            "XDG_CURRENT_DESKTOP": "GNOME", "XDG_SESSION_TYPE": "wayland", "GSETTINGS_BACKEND": "keyfile",
            "GSETTINGS_SCHEMA_DIR": f"{d}/data/glib-2.0/schemas", "GSK_RENDERER": "cairo",
            # Portals would talk to the real desktop.
            "GDK_DEBUG": "no-portals", "GTK_A11Y": "none", "SEABAG_LOCALE_DIR": f"{d}/locale",
            "DBUS_SESSION_BUS_ADDRESS": f"unix:path={d}/run/bus",
            "DBUS_SYSTEM_BUS_ADDRESS": f"unix:path={d}/run/system-bus",
        }
        if self.nautilus:
            (d / "run/bus-services/org.freedesktop.FileManager1.service").write_text(
                "[D-BUS Service]\nName=org.freedesktop.FileManager1\nExec=/usr/bin/nautilus --gapplication-service\n")
        if self.dark:
            self.env["ADW_DEBUG_COLOR_SCHEME"] = "prefer-dark"
        for bus in ("bus", "system-bus"):
            (d / f"{bus}.conf").write_text(BUS.format(d / "run", bus))
            self.spawn(["dbus-daemon", f"--config-file={d}/{bus}.conf", "--nofork"], bus)
            self.wait((d / "run" / bus).exists, "dbus-daemon", 10)
        if not self.nautilus:
            self.spawn(["gjs", "-m", str(ROOT / "tests/gui/files.js"), f"{d}/selected"], "files")
        self.spawn(["gnome-shell", "--headless", "--no-x11", "--unsafe-mode", "--virtual-monitor",
                    "{}x{}".format(*self.size), "--wayland-display", "seabag-test-0"], "shell")
        self.env["WAYLAND_DISPLAY"] = "seabag-test-0"
        self.wait(lambda: self.attempt("!Main.layoutManager._startingUp"), "GNOME Shell to start", 60)
        self.eval("""globalThis.C = imports.gi.Clutter; globalThis.GLib = imports.gi.GLib;
            const seat = global.stage.context.get_backend().get_default_seat();
            globalThis.__kb = seat.create_virtual_device(C.InputDeviceType.KEYBOARD_DEVICE);
            globalThis.__mouse = seat.create_virtual_device(C.InputDeviceType.POINTER_DEVICE);
            globalThis.__now = () => GLib.get_monotonic_time();
            globalThis.__combo = keys => [...keys.map(k => [k, 1]), ...[...keys].reverse().map(k => [k, 0])]
                .forEach(([k, down], i) => GLib.timeout_add(0, i * 8, () => {
                    __kb.notify_keyval(__now(), k, down ? C.KeyState.PRESSED : C.KeyState.RELEASED);
                    return false; }));
            __mouse.notify_absolute_motion(__now(), 5, global.stage.height - 5);
            Main.overview.hide(); true""")
        time.sleep(1)

    def spawn(self, argv, log, **more):
        with open(self.dir / f"{log}.log", "ab") as out:
            child = subprocess.Popen(argv, env=self.env, stdin=subprocess.DEVNULL, stdout=out, stderr=out, **more)
        self.children.append(child)
        return child

    # ----- shell --------------------------------------------------------------

    def eval(self, script):
        """Run JS in the shell and return its value."""
        out = subprocess.run(
            ["gdbus", "call", "--session", "--timeout", "60", "--dest", "org.gnome.Shell", "--object-path",
             "/org/gnome/Shell", "--method", "org.gnome.Shell.Eval", script], env=self.env, capture_output=True, text=True)
        match = re.fullmatch(r"\((true|false), (['\"])(.*)\2\)\s*", out.stdout, re.S)
        if not match:
            raise Failure(f"no answer from the shell: {(out.stderr or out.stdout)[:400]}")
        text = re.sub(r"\\(.)", lambda m: {"n": "\n", "t": "\t"}.get(m[1], m[1]), match[3])
        if match[1] == "false":
            raise Failure(f"JS: {text[:400]}")
        return json.loads(text) if text else None

    def attempt(self, script):
        try:
            return self.eval(script)
        except (Failure, ValueError):
            return None

    def wait(self, ready, what, seconds=10):
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            if value := ready():
                return value
            time.sleep(0.05)
        raise Failure(f"timed out: {what}; windows: {self.attempt(self.WINDOWS)}")

    WINDOWS = "global.get_window_actors().map(a => a.meta_window.title)"

    def windows(self):
        return self.eval(self.WINDOWS)

    def press(self, *keys):
        """press('Control_L', 'c'): real key events for the focused window."""
        self.eval(f"__combo([{','.join(f'C.KEY_{key}' for key in keys)}]); true")
        time.sleep(0.12 + 0.02 * len(keys))

    def type(self, text):
        for letter in text:
            self.eval(f"__combo([C.unicode_to_keysym({ord(letter)})]); true")
            time.sleep(0.03)
        time.sleep(0.2)

    def click(self, x, y, button="PRIMARY", count=1):
        """In pixels of the focused window."""
        self.eval(f"""(() => {{ const r = global.display.focus_window.get_frame_rect();
            __mouse.notify_absolute_motion(__now(), r.x + {x}, r.y + {y}); }})(); true""")
        time.sleep(0.15)
        for _ in range(count):
            self.eval(f"[1, 0].forEach(s => __mouse.notify_button(__now(), C.BUTTON_{button}, s)); true")
            time.sleep(0.05)
        time.sleep(0.35)

    def screenshot(self, path, window=True):
        """The focused window with its shadow left out, or the whole screen."""
        time.sleep(0.4)
        area = self.eval("""(() => { const r = global.display.focus_window?.get_frame_rect();
            return r ? [r.x, r.y, r.width, r.height] : null; })()""") if window else None
        call = f"screenshot_area({','.join(map(str, area))}, out," if area else "screenshot(false, out,"
        end = "screenshot_area_finish" if area else "screenshot_finish"
        Path(path).parent.mkdir(parents=True, exist_ok=True)
        self.eval(f"""globalThis.__shot = 0; (() => {{ const {{Gio, Shell}} = imports.gi;
            const out = Gio.File.new_for_path({json.dumps(str(path))}).replace(null, false, 0, null);
            new Shell.Screenshot().{call} (o, r) => {{
                try {{ o.{end}(r); }} catch (e) {{ logError(e); }} out.close(null); __shot = 1; }}); }})(); true""")
        self.wait(lambda: self.eval("__shot"), "screenshot")

    def picture(self, path):
        """The focused window alone, with transparent corners."""
        time.sleep(0.4)
        self.eval(f"""globalThis.__shot = 0; (() => {{ const {{Gio, Shell}} = imports.gi;
            const out = Gio.File.new_for_path({json.dumps(str(path))}).replace(null, false, 0, null);
            new Shell.Screenshot().screenshot_window(true, false, out, (o, r) => {{
                try {{ o.screenshot_window_finish(r); }} catch (e) {{ logError(e); }} out.close(null); __shot = 1; }}); }})();
            true""")
        self.wait(lambda: self.eval("__shot"), "screenshot")

    # ----- Seabag -------------------------------------------------------------

    def gui(self, *arguments):
        return self.spawn(["seabag-gui", *map(str, arguments)], "gui")

    def files(self, folder):
        """GNOME Files with the extension: the one that was built, or the installed one where mounting is forbidden."""
        place = subprocess.run(["pkg-config", "--variable=extensiondir", "libnautilus-extension-4"],
                               capture_output=True, text=True).stdout.strip()
        (self.dir / "extensions").mkdir()
        shutil.copy(self.build / "libseabag_nautilus.so", self.dir / "extensions/libseabag-nautilus.so")
        inside = ["bwrap", "--dev-bind", "/", "/", "--bind", str(self.dir / "extensions"), place]
        if not shutil.which("bwrap") or subprocess.run([*inside, "true"], capture_output=True).returncode:
            if not Path(place, "libseabag-nautilus.so").exists():
                raise Failure("neither bubblewrap nor an installed extension")
            inside = []
        self.spawn([*inside, "nautilus", "--new-window", str(folder)], "nautilus")
        self.wait_window(folder.name, 30)
        time.sleep(1.5)

    def wait_window(self, title, seconds=15):
        """Wait until the focused window has this title."""
        script = "global.display.focus_window?.title"
        self.wait(lambda: self.attempt(script) == title, f"the window “{title}”", seconds)
        time.sleep(0.3)

    def cli(self, *arguments, code=0):
        out = subprocess.run(["seabag", *map(str, arguments)], env=self.env, capture_output=True, text=True,
                             stdin=subprocess.DEVNULL)
        if out.returncode != code:
            raise Failure(f"seabag {arguments}: {out.returncode}, {out.stderr}")
        return out.stdout

    def selected(self):
        """What the file manager was asked to select, oldest first."""
        path = self.dir / "selected"
        return [Path(line) for line in path.read_text().splitlines()] if path.exists() else []

    def log(self, name="gui"):
        path = self.dir / f"{name}.log"
        return path.read_text(errors="replace") if path.exists() else ""

    def errors(self):
        """Complaints of the toolkit about the application."""
        return sorted({line[:300] for line in self.log().splitlines() if re.search(r"CRITICAL|WARNING|panicked", line)})
