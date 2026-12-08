#!/usr/bin/env python3
"""vm-touch.py: a real touchscreen for the Nura VM copy, through uinput, so Phosh and GTK
see a finger (libinput, touch sequences) exactly as on the phone. The VM's own virtio
multitouch never produced touch events (galaxy-s4 docs/2026-11-29-nura-phone-copy.md).

Run inside the VM as root:
  vm-touch.py serve                      create the device, read commands from /tmp/vm-touch.fifo
  echo "tap X Y MS" > /tmp/vm-touch.fifo         finger down at X,Y for MS milliseconds
  echo "swipe X1 Y1 X2 Y2 MS" > /tmp/vm-touch.fifo
Coordinates are screen pixels of the VM's 450x1000 output.
"""
import fcntl, os, struct, sys, time

W, H = 450, 1000
EV_SYN, EV_KEY, EV_ABS = 0, 1, 3
BTN_TOUCH = 0x14A
ABS_X, ABS_Y, ABS_SLOT, ABS_MT_X, ABS_MT_Y, ABS_MT_TID = 0x00, 0x01, 0x2F, 0x35, 0x36, 0x39
UI_SET_EVBIT, UI_SET_KEYBIT, UI_SET_ABSBIT, UI_SET_PROPBIT = 0x40045564, 0x40045565, 0x40045567, 0x4004556E
UI_DEV_CREATE = 0x5501
INPUT_PROP_DIRECT = 1
FIFO = "/tmp/vm-touch.fifo"


def serve():
    fd = os.open("/dev/uinput", os.O_WRONLY | os.O_NONBLOCK)
    for ev in (EV_SYN, EV_KEY, EV_ABS):
        fcntl.ioctl(fd, UI_SET_EVBIT, ev)
    fcntl.ioctl(fd, UI_SET_KEYBIT, BTN_TOUCH)
    for a in (ABS_X, ABS_Y, ABS_SLOT, ABS_MT_X, ABS_MT_Y, ABS_MT_TID):
        fcntl.ioctl(fd, UI_SET_ABSBIT, a)
    fcntl.ioctl(fd, UI_SET_PROPBIT, INPUT_PROP_DIRECT)
    absmax, absmin = [0] * 64, [0] * 64
    for a, top in ((ABS_X, W - 1), (ABS_Y, H - 1), (ABS_MT_X, W - 1), (ABS_MT_Y, H - 1), (ABS_SLOT, 9), (ABS_MT_TID, 65535)):
        absmax[a] = top
    name = b"vm-touch finger".ljust(80, b"\0")
    user_dev = name + struct.pack("HHHHi", 3, 0x1234, 0x5678, 1, 0)
    user_dev += struct.pack("64i", *absmax) + struct.pack("64i", *absmin) + struct.pack("64i", *[0] * 64) * 2
    os.write(fd, user_dev)
    fcntl.ioctl(fd, UI_DEV_CREATE)
    tid = [100]

    def ev(t, c, v):
        os.write(fd, struct.pack("llHHi", 0, 0, t, c, v))

    def syn():
        ev(EV_SYN, 0, 0)

    def down(x, y):
        tid[0] += 1
        ev(EV_ABS, ABS_SLOT, 0); ev(EV_ABS, ABS_MT_TID, tid[0]); ev(EV_ABS, ABS_MT_X, x); ev(EV_ABS, ABS_MT_Y, y)
        ev(EV_KEY, BTN_TOUCH, 1); ev(EV_ABS, ABS_X, x); ev(EV_ABS, ABS_Y, y); syn()

    def move(x, y):
        ev(EV_ABS, ABS_SLOT, 0); ev(EV_ABS, ABS_MT_X, x); ev(EV_ABS, ABS_MT_Y, y)
        ev(EV_ABS, ABS_X, x); ev(EV_ABS, ABS_Y, y); syn()

    def up():
        ev(EV_ABS, ABS_SLOT, 0); ev(EV_ABS, ABS_MT_TID, -1); ev(EV_KEY, BTN_TOUCH, 0); syn()

    if not os.path.exists(FIFO):
        os.mkfifo(FIFO, 0o666)
    os.chmod(FIFO, 0o666)
    print("ready", flush=True)
    while True:
        with open(FIFO) as f:
            for line in f:
                a = line.split()
                if not a:
                    continue
                if a[0] == "tap":
                    x, y, ms = int(a[1]), int(a[2]), float(a[3]) if len(a) > 3 else 80
                    down(x, y); time.sleep(ms / 1000); up()
                elif a[0] == "swipe":
                    # swipe x1 y1 x2 y2 [ms] [hold_ms]: hold_ms is a finger resting
                    # (with a 1 px wobble, as a real one does) before it moves.
                    x1, y1, x2, y2 = map(int, a[1:5]); ms = float(a[5]) if len(a) > 5 else 300
                    hold = float(a[6]) if len(a) > 6 else 0
                    n = max(5, int(ms // 8))
                    down(x1, y1)
                    t = 0.0
                    while t < hold:
                        time.sleep(0.016); t += 16
                        move(x1 + (1 if int(t / 16) % 2 else 0), y1)
                    for i in range(1, n + 1):
                        time.sleep(ms / 1000 / n); move(x1 + (x2 - x1) * i // n, y1 + (y2 - y1) * i // n)
                    up()
                print("done", line.strip(), flush=True)


if __name__ == "__main__":
    serve()
