"""Local control tests. Real sockets and process lifetimes, synthetic seat and PCM."""

import multiprocessing
import os
import signal
import socket
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from select import select
from unittest.mock import patch

import playback


def pair():
    return socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)


class Login:
    selected_uid = 1000

    def __init__(self, uid, leader):
        self.uid = uid
        self.sid = str(uid)
        self.leader = leader

    def valid(self):
        return not select([self.leader], [], [], 0)[0]

    def selected(self):
        return self.valid() and self.uid == self.selected_uid


def serve(control, path):
    playback.PATH = path
    path.unlink(missing_ok=True)
    playback.Login = Login
    playback.peer_uid = lambda sock: 999  # No bridge in this process test.
    with control:
        playback.Handoff(control).run()


class Control(unittest.TestCase):
    def setUp(self):
        self.temp = self.enterContext(tempfile.TemporaryDirectory())
        self.path = Path(self.temp) / "pcm"
        self.enterContext(patch.object(playback, "PATH", self.path))
        self.enterContext(patch.object(playback, "Login", Login))
        self.enterContext(patch.object(Login, "selected_uid", 1000))
        self.broker, control = self.sockets()
        self.service = playback.Handoff(control)
        self.addCleanup(self.service.revoke)
        self.leader = os.pidfd_open(os.getpid())
        self.addCleanup(os.close, self.leader)

    def sockets(self):
        tx, rx = pair()
        self.addCleanup(tx.close)
        self.addCleanup(rx.close)
        return tx, rx

    def grant(self, record):
        endpoint, display = self.sockets()
        socket.send_fds(self.broker, [record], [endpoint.fileno(), self.leader])
        self.service.dispatch()
        return endpoint, display

    def latch(self, display):
        display.settimeout(3)
        data, fds, _, _ = socket.recv_fds(display, 1, 1)
        self.assertEqual(data, b"?")
        gate = socket.socket(fileno=fds[0])
        self.addCleanup(gate.close)
        gate.settimeout(3)
        return gate

    def test_recovery_checks_selection_before_and_after_presentation(self):
        _, other = self.grant(b"recover 1 11 1001")
        self.assertEqual(other.recv(1), b"")
        endpoint, display = self.grant(b"recover 2 10 1000")
        gate = self.latch(display)
        self.assertFalse(self.path.exists())
        Login.selected_uid = 1001
        gate.sendall(b"+")
        self.service.dispatch()
        self.assertEqual(gate.recv(1), b"-")
        self.assertFalse(self.path.exists())
        Login.selected_uid = 1000
        # The broker still holds a reference. It cannot reopen this activation.
        with self.assertRaises(BrokenPipeError):
            endpoint.send(b"?")
        # A new authenticated return can still present this live login.
        _, returned = self.grant(b"offer 3 10 1000")
        restored = self.latch(returned)
        self.assertFalse(self.path.exists())
        restored.sendall(b"+")
        self.service.dispatch()
        self.assertEqual(self.service.live.generation, 10)
        self.assertTrue(self.path.is_socket())

    def test_ordinary_lock_cancel_and_withdraw_before_cutoff(self):
        _, display = self.grant(b"offer 1 10 1000")
        gate = self.latch(display)
        gate.sendall(b"+")
        self.service.dispatch()
        self.assertTrue(self.path.is_socket())
        _, cancelled = self.grant(b"offer 2 11 1001")
        self.latch(cancelled).close()
        self.service.dispatch()
        self.assertEqual(self.service.live.generation, 10)
        self.assertTrue(self.path.is_socket())
        gate.shutdown(socket.SHUT_WR)
        self.service.dispatch()
        self.assertEqual(gate.recv(1), b"-")
        self.assertFalse(self.path.exists())
        self.assertIsNone(self.service.live)

    def test_bridge_handshake_pcm_and_selection_loss(self):
        _, display = self.grant(b"recover 1 10 1000")
        gate = self.latch(display)
        gate.sendall(b"+")
        self.service.dispatch()
        with (
            socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET) as client,
            patch.object(playback, "peer_uid", return_value=1000),
            patch.object(playback, "peer_session", return_value="1000"),
            patch.object(playback.Output, "write") as write,
        ):
            client.settimeout(1)
            client.connect(str(self.path))
            self.service.dispatch()
            self.assertEqual(client.recv(1), b"=")
            client.send(b"+")
            self.service.dispatch()
            write.assert_not_called()
            block = bytes(range(4)) * 480
            route = self.service.live
            client.send(block)
            self.service.dispatch()
            write.assert_called_once_with(block, self.service.devices, route)
            Login.selected_uid = 1001
            client.send(block)
            self.service.dispatch()
            write.assert_called_once_with(block, self.service.devices, route)
            self.assertFalse(self.path.exists())
            self.assertEqual(gate.recv(1), b"-")

    def test_control_loss_can_recover_but_logout_retires_delivery(self):
        endpoint, display = self.grant(b"offer 1 10 1000")
        old = self.latch(display)
        old.sendall(b"+")
        self.service.dispatch()
        self.assertTrue(self.path.is_socket())
        self.broker.close()
        self.service.run()
        self.assertEqual(old.recv(1), b"-")
        self.assertFalse(self.path.exists())

        self.broker, control = self.sockets()
        self.service = playback.Handoff(control)
        self.addCleanup(self.service.revoke)
        socket.send_fds(
            self.broker, [b"recover 2 10 1000"], [endpoint.fileno(), self.leader]
        )
        self.service.dispatch()
        fresh = self.latch(display)
        self.assertFalse(self.path.exists())
        fresh.sendall(b"+")
        self.service.dispatch()
        self.broker.send(b"end 9")
        self.service.dispatch()
        self.assertTrue(self.path.is_socket())
        self.broker.send(b"end 10")
        self.service.dispatch()
        self.assertEqual(fresh.recv(1), b"-")
        self.assertFalse(self.path.exists())
        with self.assertRaises(BrokenPipeError):
            endpoint.send(b"?")

    def test_stale_or_malformed_records_close_received_rights(self):
        self.grant(b"offer 2 10 1000")
        before = len(os.listdir("/proc/self/fd"))
        for record in (b"offer 2 11 1001", b"end 10", b"recover 3 -1 0", b"x" * 65):
            socket.send_fds(self.broker, [record], [self.leader, self.leader])
            with self.assertRaises(ValueError):
                self.service.receive()
            self.assertEqual(len(os.listdir("/proc/self/fd")), before)

    def start_service(self):
        tx, rx = self.sockets()
        worker = multiprocessing.get_context("spawn").Process(
            target=serve, args=(rx, self.path)
        )
        worker.start()
        rx.close()

        def cleanup():
            if worker.is_alive():
                worker.kill()
            worker.join(3)
            worker.close()

        self.addCleanup(cleanup)
        return tx, worker

    def wait_presented(self):
        # A rejected client proves the new listener accepted a connection.
        for _ in range(300):
            with socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET) as client:
                client.settimeout(3)
                try:
                    client.connect(str(self.path))
                except (FileNotFoundError, ConnectionRefusedError):
                    select([], [], [], 0.01)
                    continue
                self.assertEqual(client.recv(1), b"")
                return
        self.fail("no presentation listener")

    def test_stopped_then_dead_service_two_live_leaders(self):
        leaders = []
        for _ in range(2):
            child = subprocess.Popen(
                [sys.executable, "-c", "import sys; sys.stdin.read()"],
                stdin=subprocess.PIPE,
            )
            self.addCleanup(child.wait, 3)
            self.addCleanup(child.stdin.close)
            fd = os.pidfd_open(child.pid)
            self.addCleanup(os.close, fd)
            leaders.append(fd)

        a, display = self.sockets()
        b, parked = self.sockets()
        tx, worker = self.start_service()
        socket.send_fds(tx, [b"offer 1 10 1000"], [a.fileno(), leaders[0]])
        old = self.latch(display)
        old.sendall(b"+")
        self.wait_presented()
        # A second live login has an unpresented latch.
        socket.send_fds(tx, [b"offer 2 11 1001"], [b.fileno(), leaders[1]])
        stale = self.latch(parked)
        service = old.getsockopt(socket.SOL_SOCKET, getattr(socket, "SO_PEERPIDFD", 77))
        self.addCleanup(os.close, service)
        os.kill(worker.pid, signal.SIGSTOP)
        self.assertTrue(os.WIFSTOPPED(os.waitpid(worker.pid, os.WUNTRACED)[1]))
        self.assertFalse(select([old, service], [], [], 0.05)[0])
        worker.kill()
        worker.join(3)
        self.assertIn(service, select([service], [], [], 1)[0])
        tx.settimeout(3)
        self.assertEqual(tx.recv(1), b"")
        with self.assertRaises(BrokenPipeError):
            stale.send(b"+")

        tx, restarted = self.start_service()
        socket.send_fds(tx, [b"recover 3 11 1001"], [b.fileno(), leaders[1]])
        socket.send_fds(tx, [b"recover 4 10 1000"], [a.fileno(), leaders[0]])
        fresh = self.latch(display)
        self.assertEqual(parked.recv(1), b"")
        self.assertFalse(self.path.exists())
        fresh.sendall(b"+")
        self.wait_presented()
        os.kill(restarted.pid, signal.SIGSTOP)
        self.assertTrue(os.WIFSTOPPED(os.waitpid(restarted.pid, os.WUNTRACED)[1]))
        fresh.shutdown(socket.SHUT_WR)
        self.assertFalse(select([fresh], [], [], 0.05)[0])
        os.kill(restarted.pid, signal.SIGCONT)
        self.assertEqual(fresh.recv(1), b"-")
        self.assertFalse(self.path.exists())
        self.assertFalse(select(leaders, [], [], 0)[0])
        tx.close()
        restarted.join(3)
        self.assertEqual(restarted.exitcode, 0)


if __name__ == "__main__":
    unittest.main()
