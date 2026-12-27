"""A single GPT-Live call. PCM is mono signed 16-bit little-endian at 24 kHz."""

import asyncio
import base64
import json
import logging
import os
import re
import time
from contextlib import suppress
from pathlib import Path


MODEL = "gpt-live-1.1"
URL = "wss://api.openai.com/v1/live/sessions"
HANDOFF = re.compile(
    r"(?:позовите|позови|соедините|соедини|переключите|переключи|дайте|давай)"
    r".{0,30}?(?:администратор|оператор|сотрудник|человек)"
    r"|(?:можно|хочу|нужен|нужна)\s+(?:поговорить\s+с\s+)?(?:жив\w+\s+)?"
    r"(?:администратор|оператор|сотрудник|человек)"
    r"|аллерги", re.IGNORECASE)


class LiveVoiceError(RuntimeError):
    """A safe UI error without provider payloads, transcripts, or credentials."""


def start_event():
    try:
        prompt = Path(__file__).with_name("operator-prompt.txt").read_text(encoding="utf-8-sig")
        greeting, instructions = prompt.strip().split("\n", 1)
        if not greeting.strip() or not instructions.strip():
            raise ValueError
    except (OSError, ValueError):
        raise LiveVoiceError("Проверьте файл operator-prompt.txt: приветствие и инструкции.") from None
    return {"type": "session.start", "session": {
        "model": MODEL, "instructions": instructions.strip(),
        "audio": {"format": {"type": "audio/pcm", "rate": 24000}, "output": {"voice": "marin"}},
        "input": [{"type": "message", "role": "developer", "content": [
            {"type": "input_text", "text": f"Сразу произнеси: «{greeting}» Затем слушай гостя."}]}],
        "delegation": {"type": "client"},
    }}


class LiveVoice:
    """Keep one instance per call. draft_text is unverified guest speech in RAM."""

    def __init__(self, *, api_key=None, owner_context="", connect=None):
        if not isinstance(owner_context, str) or len(owner_context) > 4000:
            raise ValueError("Owner-approved public facts must fit in 4000 characters")
        self._api_key = api_key
        self._owner_context = owner_context.strip()
        self._connect = connect or self._open
        self.draft_text = ""
        self._used = False

    def _open(self):
        from websockets.asyncio.client import connect

        key = self._api_key or os.environ.get("OPENAI_API_KEY")
        if not key or any(c.isspace() for c in key):
            raise LiveVoiceError("Live API key is missing or malformed")
        # Keep handshake headers and event payloads out of application debug logs.
        quiet_logger = logging.Logger("live.transport", level=logging.CRITICAL + 1)
        return connect(URL, additional_headers={"Authorization": "Bearer " + key},
                       compression=None, open_timeout=8, close_timeout=2, max_queue=8,
                       max_size=256 * 1024, logger=quiet_logger)

    async def run(self, incoming, on_audio, stop, on_ready, on_interrupt, on_handoff):
        if self._used:
            raise LiveVoiceError("Create a new voice session for each call")
        self._used = True
        if stop.is_set():
            return

        async def send_pcm(ws):
            while not stop.is_set():
                chunk = await incoming.get()
                if not isinstance(chunk, bytes) or not chunk or len(chunk) % 2 or len(chunk) > 48000:
                    raise LiveVoiceError("Invalid PCM input")
                await ws.send(json.dumps({"type": "session.input_audio.append",
                                          "audio": base64.b64encode(chunk).decode("ascii")}))

        async def close_session(ws):
            # The receiver is no longer reading. Drain only for finalization; never
            # replay late audio or actions. A timeout leaves final usage unknown.
            with suppress(Exception):
                async with asyncio.timeout(2):
                    await ws.send('{"type":"session.close"}')
                    while json.loads(await ws.recv()).get("type") != "session.closed":
                        pass

        async def process(ws):
            last_audio = -float("inf")
            last_output_text_end = -1
            last_user_end = -1
            delegations = set()
            while not stop.is_set():
                event = json.loads(await ws.recv())
                kind = event.get("type")
                if kind == "session.output_audio.delta":
                    pcm = base64.b64decode(event["delta"], validate=True)
                    if len(pcm) > 96000 or len(pcm) % 2:
                        raise LiveVoiceError("Invalid PCM response")
                    if pcm and not stop.is_set():
                        # The callback enqueues in the local bounded player; a
                        # stalled player must not block the receiver indefinitely.
                        async with asyncio.timeout(.5):
                            await on_audio(pcm)
                        last_audio = time.monotonic()
                elif kind == "session.output_transcript.delta":
                    last_output_text_end = max(last_output_text_end, int(event["end_ms"]))
                elif kind == "session.input_transcript.delta":
                    fragment = event["delta"]
                    if not isinstance(fragment, str):
                        raise LiveVoiceError("Invalid speech transcript")
                    start_ms, end_ms = int(event["start_ms"]), int(event["end_ms"])
                    if end_ms < start_ms:
                        raise LiveVoiceError("Invalid transcript interval")
                    # Keep the most recent dictation; times describe speech, not arrival.
                    sep = "\n" if last_user_end >= 0 and start_ms - last_user_end > 1200 else ""
                    self.draft_text = (self.draft_text + sep + fragment)[-12000:]
                    if (any(c.isalnum() for c in fragment) and end_ms > last_user_end
                            and end_ms >= last_output_text_end and time.monotonic() - last_audio < 0.5):
                        await on_interrupt()
                        last_audio = -float("inf")
                    last_user_end = max(last_user_end, end_ms)
                    if HANDOFF.search(self.draft_text[-180:]):
                        return "handoff"
                elif kind == "session.delegation.created":
                    delegation = event["delegation"]
                    if delegation.get("target") != "client":
                        raise LiveVoiceError("Unexpected delegated workflow")
                    uid = delegation["id"]
                    if not isinstance(uid, str) or not 0 < len(uid) <= 256:
                        raise LiveVoiceError("Invalid delegation ID")
                    if uid in delegations:
                        continue
                    if len(delegations) >= 128:
                        return "handoff"
                    delegations.add(uid)
                    facts = self._owner_context or "Подтверждённых сведений о меню и ценах нет."
                    await ws.send(json.dumps({"type": "session.thinking.append", "delegation_id": uid,
                                              "content": "Разрешённые сведения ресторана: " + facts},
                                             ensure_ascii=False))
                    await ws.send(json.dumps({"type": "session.commentary.append", "delegation_id": uid,
                                              "content": "Ответь кратко по доступным сведениям. Если сведений "
                                              "для ответа нет, предложи администратора. Это черновик; "
                                              "оформления или оплаты не было."}, ensure_ascii=False))
                elif kind in ("error", "session.closed"):
                    raise LiveVoiceError("Voice service ended the conversation")

        ready = False
        handed_off = False

        async def handoff():
            nonlocal handed_off
            if not handed_off:
                handed_off = True
                await on_interrupt()
                await on_handoff()

        async def exchange():
            nonlocal ready
            async with self._connect() as ws:
                await ws.send(json.dumps(start_event(), ensure_ascii=False))
                try:
                    async with asyncio.timeout(10):
                        event = json.loads(await ws.recv())
                    if event.get("type") != "session.started" or event.get("session", {}).get("model") != MODEL:
                        raise LiveVoiceError("GPT-Live 1.1 session did not start")
                    if stop.is_set():
                        return
                    ready = True
                    await on_ready()
                    sender = asyncio.create_task(send_pcm(ws))
                    receiver = asyncio.create_task(process(ws))
                    try:
                        done, _ = await asyncio.wait((sender, receiver), return_when=asyncio.FIRST_COMPLETED)
                        for task in done:
                            if task.result() == "handoff":
                                await handoff()
                    finally:
                        for task in (sender, receiver):
                            task.cancel()
                        await asyncio.gather(sender, receiver, return_exceptions=True)
                except Exception:
                    if ready and not stop.is_set():
                        await handoff()
                    raise
                finally:
                    if ready:
                        await close_session(ws)

        session = asyncio.create_task(exchange())
        stopping = asyncio.create_task(stop.wait())
        try:
            done, _ = await asyncio.wait((session, stopping), return_when=asyncio.FIRST_COMPLETED)
            if session in done:
                await session
        except LiveVoiceError:
            raise
        except Exception:
            raise LiveVoiceError("Live service unavailable; use manual handling") from None
        finally:
            try:
                if ready and not handed_off:
                    await on_interrupt()
            finally:
                for task in (session, stopping):
                    if not task.done():
                        task.cancel()
                await asyncio.gather(session, stopping, return_exceptions=True)
