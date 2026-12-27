"""Offline protocol tests. They never read an API key or connect to a model."""

import asyncio
import base64
import json
import unittest

from call_operator.openai_live import LiveVoice, LiveVoiceError, MODEL


class Socket:
    def __init__(self):
        self.events = asyncio.Queue()
        self.commands = asyncio.Queue()
        self.closed = False

    async def __aenter__(self):
        return self

    async def __aexit__(self, *exc):
        self.closed = True

    async def recv(self):
        event = await self.events.get()
        if isinstance(event, Exception):
            raise event
        return json.dumps(event)

    async def send(self, text):
        event = json.loads(text)
        self.commands.put_nowait(event)
        if event["type"] == "session.close":
            self.events.put_nowait({"type": "session.closed"})


class AdapterTest(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.ws = Socket()
        self.voice = LiveVoice(connect=lambda: self.ws, owner_context="Самовывоз с 12:00.")
        self.pcm = asyncio.Queue(2)
        self.stop = asyncio.Event()
        self.log = asyncio.Queue()

        async def audio(chunk):
            self.log.put_nowait(("audio", chunk))
        async def ready():
            self.log.put_nowait("ready")
        async def interrupt():
            self.log.put_nowait("interrupt")
        async def handoff():
            self.log.put_nowait("handoff")
        self.runner = asyncio.create_task(self.voice.run(self.pcm, audio, self.stop, ready,
                                                          interrupt, handoff))
        self.addAsyncCleanup(self.cancel_session)

    async def cancel_session(self):
        self.stop.set()
        await asyncio.wait_for(asyncio.gather(self.runner, return_exceptions=True), 4)

    async def start(self):
        cfg = (await asyncio.wait_for(self.ws.commands.get(), 1))["session"]
        self.assertEqual(cfg["model"], MODEL)
        self.assertEqual(cfg["delegation"], {"type": "client"})
        self.assertEqual(cfg["audio"]["format"], {"type": "audio/pcm", "rate": 24000})
        self.assertEqual(cfg["input"][0]["role"], "developer")
        self.ws.events.put_nowait({"type": "session.started", "session": {"model": MODEL}})
        self.assertEqual(await asyncio.wait_for(self.log.get(), 1), "ready")

    async def test_bidirectional_audio_then_client_interruption(self):
        self.pcm.put_nowait(b"\x00\x10")
        await self.start()
        command = await asyncio.wait_for(self.ws.commands.get(), 1)
        self.assertEqual(command, {"type": "session.input_audio.append", "audio": "ABA="})
        chunk = b"\x01\x02" * 8
        self.ws.events.put_nowait({"type": "session.output_audio.delta",
                                   "delta": base64.b64encode(chunk).decode("ascii")})
        self.assertEqual(await asyncio.wait_for(self.log.get(), 1), ("audio", chunk))
        self.ws.events.put_nowait({"type": "session.output_transcript.delta", "end_ms": 1000})
        self.ws.events.put_nowait({"type": "session.input_transcript.delta", "delta":"Две",
                                   "start_ms":0, "end_ms":300})
        self.ws.events.put_nowait({"type": "session.input_transcript.delta", "delta":", ой, одну",
                                   "start_ms":1010, "end_ms":1220})
        self.assertEqual(await asyncio.wait_for(self.log.get(), 1), "interrupt")
        self.assertEqual(self.voice.draft_text, "Две, ой, одну")
        self.stop.set()
        await self.runner
        self.assertTrue(self.ws.closed)

    async def test_delegation_only_once_and_handoff_on_split_request(self):
        await self.start()
        request = {"type": "session.delegation.created", "delegation": {"id":"one","target":"client"}}
        self.ws.events.put_nowait(request)
        self.ws.events.put_nowait(request)
        first = await asyncio.wait_for(self.ws.commands.get(), 1)
        second = await asyncio.wait_for(self.ws.commands.get(), 1)
        self.assertEqual((first["type"], second["type"]),
                         ("session.thinking.append", "session.commentary.append"))
        self.assertEqual(second["delegation_id"], "one")
        self.assertIn("12:00", first["content"])
        self.ws.events.put_nowait({"type":"session.input_transcript.delta", "delta":"Позовите адми",
                                   "start_ms":100,"end_ms":900})
        self.ws.events.put_nowait({"type":"session.input_transcript.delta","delta":"нистратора.",
                                   "start_ms":900,"end_ms":1400})
        self.assertEqual(await asyncio.wait_for(self.log.get(), 1), "interrupt")
        self.assertEqual(await asyncio.wait_for(self.log.get(), 1), "handoff")
        await asyncio.wait_for(self.runner, 1)
        self.assertTrue(self.ws.closed)
        self.assertEqual((await self.ws.commands.get())["type"], "session.close")
        self.assertTrue(self.ws.commands.empty())

    async def test_provider_failure_is_sanitized_and_has_no_automatic_retry(self):
        await self.start()
        self.ws.events.put_nowait(OSError("sensitive simulated transcript or credential"))
        with self.assertRaisesRegex(LiveVoiceError, "^Live service unavailable; use manual handling$"):
            await asyncio.wait_for(self.runner, 1)
        self.assertEqual(await self.log.get(), "interrupt")
        self.assertEqual(await self.log.get(), "handoff")
        self.assertTrue(self.ws.closed)

    async def test_stop_before_ready_does_not_send_caller_audio(self):
        await asyncio.wait_for(self.ws.commands.get(), 1)
        self.pcm.put_nowait(b"\x01\x02")
        self.stop.set()
        await asyncio.wait_for(self.runner, 1)
        self.assertTrue(self.ws.commands.empty())
        self.assertTrue(self.ws.closed)
        self.assertTrue(self.log.empty())

    async def test_refuses_other_model(self):
        self.ws.events.put_nowait({"type":"session.started", "session":{"model":"another-model"}})
        with self.assertRaisesRegex(LiveVoiceError, "did not start"):
            await asyncio.wait_for(self.runner, 1)
        self.assertTrue(self.log.empty())


if __name__ == "__main__":
    unittest.main()
