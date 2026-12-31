"""Use only with a disposable local rusty_mux test server (creates a shell)."""
import os, subprocess, sys, threading, queue, time
socket = sys.argv[1]
binary = sys.argv[2]
def connect(*args):
    global p, frames
    p = subprocess.Popen([binary, socket, *args], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, encoding='utf8')
    frames = queue.Queue()
    def pump(child, dest):
        for line in child.stdout:
            dest.put(line.strip('\n'))
        dest.put('EOF')
    threading.Thread(target=pump, args=(p,frames), daemon=True).start()
    send('size 58 16')
    send('focus')
def send(event):
    print(event,file=p.stdin,flush=True)
def wait(match):
    deadline = time.monotonic()+7
    while time.monotonic()<deadline:
        frame = frames.get(timeout=7)
        print(frame[:220],flush=True)
        if frame=='EOF' or frame.startswith('Error'):raise RuntimeError(frame)
        if match(frame):return frame.split('\t')
    raise TimeoutError
def arrange(action):
    send("arrange "+action)
    assert wait(lambda f:f.startswith("@arranged"))[1]=='ok', action

def observe(parent,operation=None):
    global p,frames
    saved=p,frames
    connect(parent)
    try:
        wait(lambda f:f.startswith("Live"))
        if operation:
            arrange(operation)
        send("list")
        return wait(lambda f:f.startswith("@layout"))[1]
    finally:
        send("detach")
        stop()
        p,frames=saved

def enter(text):
    send('text:'+text)
    send('Enter')
def stop():
    if p.poll() is None:
        p.stdin.close()
        p.wait(4)
connect()
try:
    block = wait(lambda f:f.startswith(('Live\t','Live|')) and len(f.split('\t'))==20)[1]
    send('list')
    assert block in wait(lambda f:f.startswith('@blocks\t'))[1::2]
    enter('echo PYR_MUX_TEST')
    wait(lambda f:f.count('PYR_MUX_TEST')>=2)
    send('find pyr_mux_test')
    wait(lambda f:f.startswith('Live|') and '|2' in f.split('\t')[0])
    send('find-stop')
    send('blur')
    wait(lambda f:f.startswith('View only'))
    stop()
    for side in ('right', 'down'):
        connect(block,side)
        sibling = wait(lambda f:f.startswith('Live'))[1]
        assert sibling != block
        send('list')
        pair = wait(lambda f:f.startswith('@layout\t'))
        axis = 'cols' if side == 'right' else 'rows'
        assert pair[1] == f'{block} {sibling} {axis}:500', pair
        listed = wait(lambda f:f.startswith('@blocks\t'))[1::2]
        assert sibling in listed and block in listed
        enter('echo PYR_SPLIT_CHECK')
        wait(lambda f:f.count('PYR_SPLIT_CHECK')>=2)
        send('detach')
        stop()
        connect(sibling,'down')
        third = wait(lambda f:f.startswith('Live'))[1]
        send('list')
        tree = wait(lambda f:f.startswith('@layout\t'))
        assert tree[1] == f'{block} {sibling} {third} rows:500 {axis}:500', tree
        arrange('place 15,20,60,55')
        assert observe(block)==f'{block} {sibling} {axis}:500 {third} float:15,20,60,55'
        arrange('place 10,10,65,60')
        assert observe(sibling).endswith(f'{third} float:10,10,65,60')
        both = observe(sibling, 'place 5,5,55,55')
        assert both == f'{block} {third} float:10,10,65,60 {sibling} float:5,5,55,55', both
        arrange('raise')
        raised = observe(block)
        assert raised.endswith(f'{third} float:10,10,65,60'), raised
        arrange('lower')
        assert observe(block) == both
        free = observe(block,'place 0,0,40,50')
        assert free == f'{third} float:10,10,65,60 {sibling} float:5,5,55,55 {block} float:0,0,40,50', free
        assert observe(sibling) == free
        assert observe(block, 'dock') == both
        observe(sibling, 'dock')
        arrange('dock')
        assert 'float:' not in observe(block)
        enter('exit')
        wait(lambda f:f.startswith('Closed'))
        stop()
        connect(sibling)
        wait(lambda f:f.startswith('Live') and 'PYR_SPLIT_CHECK' in f)
        enter('exit')
        wait(lambda f:f.startswith('Closed'))
        stop()
    connect(block)
    wait(lambda f:f.startswith('Live') and 'PYR_MUX_TEST' in f)
    arrange('place 5,5,60,60')
    send('list')
    assert wait(lambda f:f.startswith('@layout\t'))[1] == f'{block} float:5,5,60,60'
    arrange('dock')
    send('list')
    assert wait(lambda f:f.startswith('@layout\t'))[1] == block
    send('size 64 18')
    wait(lambda f:len(f.split('\t'))==22)
    enter('exit')
    wait(lambda f:f.startswith('Closed'))
    print('Two-client placement, stacking and docking, live input, nested splits, listing, detach, lease release, checkpoint reattach and resize passed')
finally:
    stop()
