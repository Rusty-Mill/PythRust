"""Check 2x layout after a real resize on Windows or X11."""
import ctypes as c
from ctypes import wintypes
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile
import time

with tempfile.TemporaryDirectory() as folder:
    src = Path(folder) / "scale.pyr"
    title = "ScaleCheck" + str(os.getpid())
    src.write_text(f'''import ui

def main():
    window = ui.Window("{title}", 320, 180)
    window.show()
    while True:
        event = window.event(100)
        if event == "close":
            break
        if window.width == 400 and window.height == 250:
            print("scaled")
            break
    window.close()

main()
''')
    env = dict(os.environ, PYTHRUST_UI_SCALE="2", WAYLAND_DISPLAY="use-x11-for-test")
    p = sp.Popen([sys.argv[1], "run", str(src)], env=env, stdout=sp.PIPE, text=True)
    try:
        for _ in range(100):
            time.sleep(.1)
            assert p.poll() is None
            if os.name == "nt":
                user = c.windll.user32
                handle = user.FindWindowW(None, title)
            else:
                handle = sp.run(["xdotool", "search", "--onlyvisible", "--name", "^"+title+"$"],
                                capture_output=True, text=True).stdout.strip()
            if handle:
                break
        assert handle
        time.sleep(1.5)
        if os.name == "nt":
            rect = wintypes.RECT()
            assert user.GetClientRect(handle, c.byref(rect))
            assert (rect.right, rect.bottom) == (640, 360)
            assert user.GetWindowRect(handle, c.byref(rect))
            assert user.SetWindowPos(handle, 0, 0, 0, rect.right-rect.left+160,
                                     rect.bottom-rect.top+140, 6)
        else:
            size = sp.check_output(["xdotool", "getwindowgeometry", "--shell", handle], text=True)
            assert "WIDTH=640" in size and "HEIGHT=360" in size, size
            sp.run(["xdotool", "windowsize", handle, "800", "500"], check=True)
        out, _ = p.communicate(timeout=8)
        assert p.returncode == 0 and out.strip() == "scaled", out
        print("2x window and logical resize passed")
    finally:
        if p.poll() is None:
            p.terminate()
            p.wait(5)
