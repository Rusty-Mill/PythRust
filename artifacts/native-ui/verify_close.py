"""Run with a PythRust executable path on Windows or Linux/X11."""
import ctypes as c
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile
import time

TITLE = "PythRust  /  Workbench"

if os.name == "nt":
    u = c.windll.user32

    def find(pid):
        hwnd = 0
        while True:
            hwnd = u.FindWindowExW(0, hwnd, None, TITLE)
            if not hwnd:
                return None
            owner = c.c_ulong()
            u.GetWindowThreadProcessId(hwnd, c.byref(owner))
            if owner.value == pid:
                return hwnd

    def edit(hwnd):
        # Filter commands, dismiss, then type into the original editor.
        for vk in [0x71, 0x1B, 0x73, 0x1B]:
            scan = u.MapVirtualKeyW(vk, 0) << 16
            assert u.PostMessageW(hwnd, 0x100, vk, scan | 1)
            assert u.PostMessageW(hwnd, 0x101, vk, scan | 0xc0000001)
            if vk == 0x71:
                for ch in "terminal":
                    assert u.PostMessageW(hwnd, 0x102, ord(ch), 1)
            time.sleep(.7)
        assert u.PostMessageW(hwnd, 0x102, ord("x"), 1)

    def close(hwnd):
        assert u.PostMessageW(hwnd, 0x10, 0, 0)

    def save(hwnd):
        for vk in [17, 83]:
            scan = u.MapVirtualKeyW(vk, 0) << 16
            assert u.PostMessageW(hwnd, 0x100, vk, scan | 1)
            time.sleep(.15)
        for vk in [83, 17]:
            scan = u.MapVirtualKeyW(vk, 0) << 16
            assert u.PostMessageW(hwnd, 0x101, vk, scan | 0xc0000001)

else:
    os.environ["WAYLAND_DISPLAY"] = "use-x11-for-test"
    lib = c.CDLL("libX11.so.6")
    lib.XOpenDisplay.restype = c.c_void_p
    display = c.c_void_p(lib.XOpenDisplay(None))
    assert display

    def find(pid):
        result = sp.run(["xdotool", "search", "--onlyvisible", "--name", "^"+TITLE+"$"],
                        capture_output=True, text=True).stdout.splitlines()
        # X11 minifb does not always publish a PID. Refuse ambiguous windows.
        if len(result) == 1:
            return int(result[0])
        return None

    def edit(hwnd):
        sp.run(["xdotool", "windowfocus", str(hwnd)], check=True)
        sp.run(["xdotool", "key", "--window", str(hwnd), "F1"], check=True)
        time.sleep(.5)
        sp.run(["xdotool", "keydown", "--window", str(hwnd), "Return"], check=True)
        time.sleep(.25)
        sp.run(["xdotool", "keyup", "--window", str(hwnd), "Return"], check=True)

    def close(hwnd):
        # Send WM_DELETE_WINDOW, as a window manager would, without destroying it.
        ev = (c.c_long * 24)()
        ev[0], ev[3], ev[4] = 33, display.value, hwnd
        ev[5] = lib.XInternAtom(display, b"WM_PROTOCOLS", 0)
        ev[6] = 32
        ev[7] = lib.XInternAtom(display, b"WM_DELETE_WINDOW", 0)
        assert lib.XSendEvent(display, hwnd, 0, 0, c.byref(ev))
        lib.XFlush(display)

    def save(hwnd):
        sp.run(["xdotool", "windowfocus", str(hwnd)], check=True)
        sp.run(["xdotool", "key", "--window", str(hwnd), "F1"], check=True)
        time.sleep(.5)
        sp.run(["xdotool", "key", "--window", str(hwnd), "--delay", "80", "ctrl+s"], check=True)


def window(proc, old=None):
    for _ in range(100):
        assert proc.poll() is None, f"closed before confirmation ({proc.returncode})"
        hwnd = find(proc.pid)
        if hwnd and (hwnd != old or os.name != "nt"):
            time.sleep(1.6)
            return hwnd
        time.sleep(.1)
    raise RuntimeError("no new workbench window")


with tempfile.TemporaryDirectory() as folder:
    src = Path(folder) / "draft.pyr"
    src.write_text("original")
    if os.name != "nt":
        assert not sp.run(["xdotool", "search", "--name", "^"+TITLE+"$"],
                          capture_output=True).stdout, "close other workbenches first"
    proc = sp.Popen([sys.argv[1], "workbench", str(src)])
    try:
        handle = window(proc)
        edit(handle)
        time.sleep(.7)
        for _ in range(2):
            print("close", _ + 1, handle, flush=True)
            close(handle)
            time.sleep(1)
            handle = window(proc, handle)
            assert src.read_text() == "original"
        save(handle)
        time.sleep(.8)
        expected = "xoriginal" if os.name == "nt" else "\noriginal"
        assert src.read_text() == expected, repr(src.read_text())
        close(handle)
        assert proc.wait(5) == 0
        print("Repeated OS close kept the draft. Save and clean exit passed.")
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(5)
