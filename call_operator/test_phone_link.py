"""Exercise the PC call controller and its wire protocol without ADB or a phone."""

import asyncio
import unittest
from unittest.mock import AsyncMock, patch

from call_operator import phone_link as link


class Child:
    """In-memory subprocess with the same framed stdin/stdout as the Android child."""

    def __init__(self, on_take=b"H"):
        self.stdout = asyncio.StreamReader()
        self.stdin = self
        self.returncode = None
        self.sent = []
        self.first_audio = asyncio.Event()
        self.on_take = on_take

    def write(self, data):
        kind, size = link.HEADER.unpack(data[:link.HEADER.size])
        payload = data[link.HEADER.size:]
        if len(payload) != size:
            raise AssertionError("Invalid PC packet")
        self.sent.append((kind, payload))
        if kind == b"A":
            self.first_audio.set()
        if kind == b"T" and self.on_take and not self.stdout.at_eof():
            ack, self.on_take = self.on_take, None
            self.emit(ack)

    def emit(self, kind, data=b""):
        self.stdout.feed_data(link.packet(kind, data))

    async def drain(self):
        await asyncio.sleep(0)

    def is_closing(self):
        return self.returncode is not None

    def close(self):
        if self.returncode is None:
            self.stdout.feed_eof()
            self.returncode = 0

    async def wait(self):
        if self.returncode is None:
            raise AssertionError("Close PC stdin before waiting")
        return self.returncode


class Voice:
    def __init__(self):
        self.started = asyncio.Event()
        self.interrupt = None
        self.handoff = None
        self.audio = None
        self.input = None

    async def run(self, incoming, on_audio, stop, on_ready, on_interrupt, on_handoff):
        self.input = incoming
        self.audio = on_audio
        self.interrupt = on_interrupt
        self.handoff = on_handoff
        await on_ready()
        self.started.set()
        await stop.wait()


class PhoneTest(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.child = Child()
        self.phone = link.Phone("fake-adb", "TEST")
        self.reported = []
        self.session = link.Session(self.phone, lambda k, v: self.reported.append((k, v)))
        self.voice = Voice()
        self.phone.stage = AsyncMock()
        self.spawn = self.enterContext(patch.object(
            link.asyncio, "create_subprocess_exec", new=AsyncMock(return_value=self.child)))
        self.task = None

    async def asyncTearDown(self):
        if self.task is not None and not self.task.done():
            self.session.take()
            self.child.close()
            await asyncio.wait_for(asyncio.gather(self.task, return_exceptions=True), 2)

    async def start(self):
        self.child.emit(b"R")
        self.task = asyncio.create_task(self.session.run(self.voice))
        await asyncio.wait_for(self.voice.started.wait(), 1)

    async def wait_packet(self, kind, pcm):
        async with asyncio.timeout(1):
            while (kind, pcm) not in self.child.sent:
                await asyncio.sleep(.001)

    async def test_take_is_latched_even_with_a_full_output_queue(self):
        self.session.output = asyncio.Queue(2)
        await self.start()
        old = b"\x01\x02" * (link.FRAME // 2)
        queued = asyncio.create_task(self.voice.audio(old * 12))
        await asyncio.wait_for(self.child.first_audio.wait(), 1)
        before_take = len(self.child.sent)
        self.session.take()
        self.session.take()
        self.assertEqual(self.child.sent[before_take], (b"T", b""))
        await self.voice.audio(old)
        await asyncio.wait_for(self.task, 1)
        queued.cancel()
        await asyncio.gather(queued, return_exceptions=True)
        self.assertNotIn(b"A", [k for k, _ in self.child.sent[before_take:]])
        self.assertEqual(self.phone.ack, b"H")
        self.assertTrue(self.phone.closed)

    async def test_interruption_clears_old_reply_but_next_reply_plays(self):
        self.session.output = asyncio.Queue(2)
        await self.start()
        old = b"\x01\x02" * (link.FRAME // 2)
        new = b"\x03\x04" * (link.FRAME // 2)
        blocked = asyncio.create_task(self.voice.audio(old * 9))
        await asyncio.wait_for(self.child.first_audio.wait(), 1)
        await self.voice.interrupt()
        mark = self.child.sent.index((b"I", b""))
        await asyncio.wait_for(blocked, 1)
        await self.voice.audio(new)
        await self.wait_packet(b"A", new)
        self.assertNotIn((b"A", old), self.child.sent[mark + 1:])
        self.assertFalse(self.session.taken)
        self.session.take()
        await asyncio.wait_for(self.task, 1)

    async def test_fragmented_phone_packet_recovers_exact_pcm(self):
        await self.start()
        pcm = b"\0\x20" * 480
        data = link.packet(b"A", pcm)
        for fragment in (data[:1], data[1:3], data[3:7], data[7:]):
            self.child.stdout.feed_data(fragment)
            await asyncio.sleep(0)
        self.assertEqual(await asyncio.wait_for(self.voice.input.get(), 1), pcm)
        self.assertIn(("level", 25), self.reported)
        self.child.emit(b"H", b"PHONE_UNMUTED")
        await asyncio.wait_for(self.task, 1)
        self.assertTrue(self.session.taken)
        self.assertEqual(self.phone.ack, b"H")

    async def test_transport_eof_never_confirms_release(self):
        await self.start()
        self.child.close()
        with self.assertRaises(asyncio.IncompleteReadError):
            await asyncio.wait_for(self.task, 1)
        self.assertTrue(self.session.taken)
        self.assertIsNone(self.phone.ack)
        self.assertIn("Подтверждения", self.session.reason)
        self.assertTrue(self.phone.closed)

    async def test_short_payload_and_oversize_are_not_pcm(self):
        for data, error in ((link.HEADER.pack(b"A", 8) + b"\0\0", asyncio.IncompleteReadError),
                            (link.HEADER.pack(b"A", 1), link.PhoneError),
                            (link.HEADER.pack(b"A", link.MAX_PACKET + 2), link.PhoneError)):
            with self.subTest(error=error):
                stream = asyncio.StreamReader()
                stream.feed_data(data)
                stream.feed_eof()
                with self.assertRaises(error):
                    await link.read_packet(stream)

    async def test_take_during_staging_never_launches_voice_or_child(self):
        entered, resumed = asyncio.Event(), asyncio.Event()
        async def stage():
            entered.set()
            await resumed.wait()
        self.phone.stage = stage
        self.task = asyncio.create_task(self.session.run(self.voice))
        await asyncio.wait_for(entered.wait(), 1)
        self.session.take()
        resumed.set()
        await asyncio.wait_for(self.task, 1)
        self.spawn.assert_not_awaited()
        self.assertFalse(self.voice.started.is_set())
        self.assertTrue(self.phone.closed)

    async def test_take_while_waiting_for_phone_ready_consumes_ack(self):
        self.task = asyncio.create_task(self.session.run(self.voice))
        async with asyncio.timeout(1):
            while self.phone.process is None:
                await asyncio.sleep(0)
        self.session.take()
        await asyncio.wait_for(self.task, 1)
        self.assertFalse(self.voice.started.is_set())
        self.assertEqual(self.phone.ack, b"H")
        self.assertTrue(self.phone.closed)

    async def test_take_races_process_creation_and_keeps_release_receipt(self):
        entered, spawned = asyncio.Event(), asyncio.Event()
        async def spawn(*args, **kwargs):
            entered.set()
            await spawned.wait()
            return self.child
        self.spawn.side_effect = spawn
        self.task = asyncio.create_task(self.session.run(self.voice))
        await asyncio.wait_for(entered.wait(), 1)
        self.session.take()
        spawned.set()
        await asyncio.wait_for(self.task, 1)
        self.assertFalse(self.voice.started.is_set())
        self.assertTrue(self.phone.closed)
        self.assertEqual(self.phone.ack, b"H")

    async def test_natural_end_during_requested_handoff_is_not_confirmed_takeover(self):
        self.child.on_take = None
        await self.start()
        await self.voice.handoff()
        # The model's request stops the reader before Android finishes cleanup.
        # Its terminal packet is then read during close(), as on a busy device.
        asyncio.get_running_loop().call_later(.03, self.child.emit, b"X")
        await asyncio.wait_for(self.task, 1)
        self.assertEqual(self.phone.ack, b"X")
        self.assertNotIn("передан администратору", self.session.reason.lower())


if __name__ == "__main__":
    unittest.main()
