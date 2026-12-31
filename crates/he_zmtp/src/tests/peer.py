# The other side of interop.rs: libzmq by way of pyzmq. Each line of stdin is a case; "at ENDPOINT", "synced" and "ok" go back.
import queue, sys, threading, time
import zmq
from zmq.auth.thread import ThreadAuthenticator

SIZES = [0, 1, 255, 256, 8191, 8192, 65535, 65536, 1_000_000]
MESSAGES = [[b"t%d" % n, b"", bytes(i % 251 for i in range(251)) * (n // 251 + 1)] for n in SIZES] + [[b"t"], [b"t", b""]]
MESSAGES += [[b"t%d" % i] for i in range(500)]

lines = queue.Queue()
threading.Thread(target=lambda: [lines.put(l.split()) for l in sys.stdin], daemon=True).start()
context = zmq.Context()
auth = ThreadAuthenticator(context)
auth.start()
auth.configure_plain(domain="*", passwords={"ann": "secret"})
auth.configure_curve(domain="*", location=zmq.auth.CURVE_ALLOW_ANY)


def say(*a):
    print(*a, flush=True)


def run(kind, other, mechanism, how, at, *keys):
    s = context.socket(getattr(zmq, kind))
    s.linger, s.rcvtimeo, s.sndtimeo = 10_000, 10_000, 10_000
    s.setsockopt(zmq.HEARTBEAT_IVL, 30)
    s.setsockopt(zmq.HEARTBEAT_TTL, 5000)
    s.setsockopt(zmq.HEARTBEAT_TIMEOUT, 5000)
    if mechanism == "plain":
        if how == "bind":
            s.plain_server = True
        else:
            s.plain_username, s.plain_password = b"ann", b"secret"
    if mechanism == "curve":
        s.curve_publickey, s.curve_secretkey = (k.encode() for k in keys[:2])
        if how == "bind":
            s.curve_server = True
        else:
            s.curve_serverkey = keys[2].encode()
    if kind in ("REQ", "DEALER", "ROUTER"):
        s.setsockopt(zmq.IDENTITY, b"py")
    if kind == "SUB":
        s.subscribe(b"t")
    if how == "bind":
        s.bind("tcp://127.0.0.1:*")
        say("at", s.getsockopt_string(zmq.LAST_ENDPOINT))
    else:
        s.connect(at)
    front = [b""] if other == "REP" and kind == "DEALER" else []

    def send():
        for m in MESSAGES:
            s.send_multipart(front + m)

    def recv():
        for m in MESSAGES:
            g = s.recv_multipart()
            while g == [b"tsync"]:
                g = s.recv_multipart()
            assert g == front + m, (g[0], len(g), m[0])

    if kind == "REQ":
        for m in MESSAGES:
            s.send_multipart(m)
            assert s.recv_multipart() == m
    elif kind == "REP":
        for m in MESSAGES:
            assert s.recv_multipart() == m
            s.send_multipart(m)
    elif kind == "ROUTER":
        for m in MESSAGES:
            g = s.recv_multipart()
            assert g[0] == b"rs" and g[-len(m):] == m, g[0]
            s.send_multipart(g)
    elif kind == "PUB":
        while lines.empty():
            s.send(b"tsync")
            zmq.zmq_poll([], 5)
        assert lines.get() == ["go"]
        s.send(b"unwanted")
        send()
    elif kind == "XPUB":
        assert s.recv() == b"\x01t"
        s.send(b"unwanted")
        send()
        assert s.recv() == b"\x00t"
    elif kind == "SUB":
        assert s.recv() == b"tsync"
        say("synced")
        recv()
    elif kind == "XSUB":
        s.send(b"\x01t")
        recv()
        s.send(b"\x00t")
    elif kind == "PUSH":
        send()
    elif kind == "PULL":
        recv()
    else:
        send()
        time.sleep(0.2)  # only heartbeats
        recv()
    # (closed right after sending, libzmq 4.3.5 now and then loses the last messages, also between two of its own sockets)
    assert lines.get(timeout=20) == ["bye"]
    s.close()


while True:
    run(*lines.get())
    say("ok")
