"""A single manually opened call. All PCM is signed little-endian mono at 24 kHz."""

import asyncio
import contextlib
import json
import math
import os
from pathlib import Path
import struct
import subprocess
import time
import uuid


RATE = 24000
FRAME = RATE * 2 // 50  # 20 ms of mono PCM16
HEADER = struct.Struct(">cI")
MAX_PACKET = 128 * 1024
DEVICE_CLASS = "com.droidbridge.call.CallAudio"
JAR = Path(__file__).resolve().parent / "android" / "build" / "call-audio.jar"


class PhoneError(Exception):
    pass


def windows_options():
    return {"creationflags": subprocess.CREATE_NO_WINDOW} if os.name == "nt" else {}


async def adb_command(adb, *args, timeout=8):
    proc = await asyncio.create_subprocess_exec(
        adb, *args, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, **windows_options())
    try:
        out, _ = await asyncio.wait_for(proc.communicate(), timeout)
    finally:
        if proc.returncode is None:
            with contextlib.suppress(ProcessLookupError):
                proc.kill()
            await proc.wait()
    if proc.returncode:
        raise PhoneError("Команда ADB не выполнена. Проверь подключение и разрешение на Pixel.")
    return out


async def devices(adb):
    output = (await adb_command(adb, "devices", "-l")).decode(errors="replace")
    result = []
    for row in output.splitlines():
        fields = row.split()
        if len(fields) >= 2 and fields[1] == "device":
            model = next((x[6:].replace("_", " ") for x in fields[2:] if x.startswith("model:")), "")
            result.append((fields[0], model))
    return result


def packet(kind, payload=b""):
    return HEADER.pack(kind, len(payload)) + payload


async def read_packet(stream):
    kind, size = HEADER.unpack(await stream.readexactly(HEADER.size))
    if size > MAX_PACKET or (kind == b"A" and (not size or size % 2)):
        raise PhoneError("Телефон прислал неподдерживаемый аудиокадр.")
    return kind, await stream.readexactly(size)


def device_message(data):
    # Agent errors are fixed short strings. Discard terminal controls.
    return "".join(c for c in data.decode("utf-8", "replace") if c.isprintable())[:240]


class Phone:
    def __init__(self, adb, serial):
        self.adb = adb
        self.serial = serial
        self.remote = "/data/local/tmp/droidbridge-call-" + uuid.uuid4().hex + ".jar"
        self.process = None
        self.staged = False
        self.closed = False
        self.release_requested = False
        self.ready = False
        self.ack = None

    async def stage(self):
        if not JAR.is_file():
            raise PhoneError("В поставке отсутствует Android-модуль call-audio.jar.")
        self.staged = True  # A partial push is also removed by close().
        await adb_command(self.adb, "-s", self.serial, "push", str(JAR), self.remote, timeout=15)

    def device_args(self, mode):
        return ("-s", self.serial, "shell", "-T", f"CLASSPATH={self.remote}",
                "app_process", "/", DEVICE_CLASS, mode)

    async def probe(self):
        await self.stage()
        data = await adb_command(self.adb, *self.device_args("probe"))
        try:
            info = json.loads(data)
            if not isinstance(info, dict):
                raise ValueError
            return info
        except (UnicodeError, ValueError):
            raise PhoneError("Pixel не вернул результат проверки системного аудио.") from None

    async def start(self):
        await self.stage()
        if self.release_requested:
            return
        self.process = await asyncio.create_subprocess_exec(
            self.adb, *self.device_args("serve"), stdin=subprocess.PIPE,
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, **windows_options())
        if self.release_requested:
            self.send(b"T")
            return
        kind, data = await asyncio.wait_for(read_packet(self.process.stdout), 8)
        if self.release_requested and kind in (b"H", b"X"):
            self.ack = kind
            return
        if kind != b"R":
            raise PhoneError(device_message(data) if kind == b"E" else "Телефон не открыл аудио звонка.")
        self.ready = True

    def send(self, kind, data=b""):
        if kind == b"T":
            self.release_requested = True
        elif self.release_requested:
            return
        if self.process and self.process.returncode is None and not self.process.stdin.is_closing():
            self.process.stdin.write(packet(kind, data))

    async def close(self):
        if self.closed:
            return
        self.closed = True
        if self.process:
            with contextlib.suppress(OSError, RuntimeError):
                self.send(b"T")
            if not self.ack:
                try:
                    async with asyncio.timeout(1.5):
                        while True:
                            kind, _ = await read_packet(self.process.stdout)
                            if kind in (b"H", b"X"):
                                self.ack = kind
                                break
                except (TimeoutError, EOFError, OSError, PhoneError):
                    pass
            with contextlib.suppress(OSError, RuntimeError):
                self.process.stdin.close()
            try:
                await asyncio.wait_for(self.process.wait(), 1.2)
            except TimeoutError:
                with contextlib.suppress(ProcessLookupError):
                    self.process.kill()
                await self.process.wait()
        if self.staged:
            with contextlib.suppress(OSError, TimeoutError, PhoneError):
                await adb_command(self.adb, "-s", self.serial, "shell", "rm", "-f", self.remote, timeout=3)


def test_signal():
    """Three short notes for a far-end listener; no audio file or speech service."""
    out = bytearray()
    for hz in (440, 620, 830):
        length = RATE // 3
        for i in range(length):
            envelope = min(1, i / 140, (length - i) / 140)
            out.extend(struct.pack("<h", int(3100 * envelope * math.sin(2 * math.pi * hz * i / RATE))))
        out.extend(bytes(RATE // 8 * 2))
    return bytes(out)


class Session:
    """The GUI thread schedules take() directly on this session's event loop."""
    def __init__(self, phone, report):
        self.phone = phone
        self.report = report
        self.stop = asyncio.Event()
        self.taken = False
        self.incoming = asyncio.Queue(maxsize=25)
        self.output = asyncio.Queue(maxsize=100)
        self.generation = 0
        self.meter_at = 0.
        self.reason = ""

    def take(self):
        if self.taken:
            return
        self.taken = True
        self.generation += 1
        self.stop.set()
        with contextlib.suppress(OSError, RuntimeError):
            self.phone.send(b"T")

    async def interrupt(self):
        if self.taken:
            return
        self.generation += 1
        while not self.output.empty():
            self.output.get_nowait()
        self.phone.send(b"I")

    async def audio(self, data):
        generation = self.generation
        if not isinstance(data, bytes) or len(data) % 2:
            raise PhoneError("Некорректный формат звука от голосового сервиса.")
        for pos in range(0, len(data), FRAME):
            if self.taken or generation != self.generation:
                return
            await self.output.put((generation, data[pos:pos+FRAME]))

    async def reader(self):
        while not self.taken:
            kind, data = await read_packet(self.phone.process.stdout)
            if kind == b"A":
                if self.taken:
                    return
                # Keep fresh speech when the upstream temporarily stalls.
                if self.incoming.full():
                    self.incoming.get_nowait()
                self.incoming.put_nowait(data)
                now = time.monotonic()
                if now - self.meter_at > .22:
                    peak = max((abs(v[0]) for v in struct.iter_unpack("<h", data)), default=0)
                    self.report("level", round(peak * 100 / 32768))
                    self.meter_at = now
            elif kind in (b"H", b"X"):
                self.phone.ack = kind
                self.reason = "Телефон завершил аудиосеанс."
                return
            elif kind == b"E":
                raise PhoneError(device_message(data))
            else:
                raise PhoneError("Неизвестное событие от телефона.")

    async def writer(self):
        while not self.taken:
            generation, chunk = await self.output.get()
            if generation != self.generation or self.taken:
                continue
            self.phone.send(b"A", chunk)
            await asyncio.wait_for(self.phone.process.stdin.drain(), .5)
            await asyncio.sleep(len(chunk) / (RATE * 2))

    async def run(self, voice=None):
        jobs = []
        try:
            await self.phone.start()
            if self.taken:
                return
            async def ready():
                self.report("state", "GPT-Live подключён. Идёт разговор.")

            async def handoff():
                self.reason = "Запрошен подхват администратором."
                self.take()

            async def tones():
                self.report("state", "Проба: три сигнала каждые 4 секунды, максимум минуту.")
                signal_bytes = test_signal()
                for _ in range(15):
                    await self.audio(signal_bytes)
                    await asyncio.sleep(4)
                self.reason = "Минута проверки закончилась."

            source = (voice.run(self.incoming, self.audio, self.stop, ready,
                                self.interrupt, handoff) if voice else tones())
            jobs = [asyncio.create_task(coro) for coro in
                    (self.reader(), self.writer(), source, self.stop.wait())]
            done, _ = await asyncio.wait(jobs, return_when=asyncio.FIRST_COMPLETED)
            for task in done:
                task.result()
        finally:
            self.take()
            for task in jobs:
                task.cancel()
            if jobs:
                await asyncio.gather(*jobs, return_exceptions=True)
            await self.phone.close()
            if self.phone.process is not None and not self.phone.ack:
                self.reason = "Подтверждения от Pixel нет. Проверь звук и микрофон в окне звонка."
            elif self.phone.ack == b"H":
                self.reason = "Pixel отключил звук ИИ. Если микрофон всё ещё выключен, включи его на Pixel."
            elif self.phone.ack == b"X":
                self.reason = "Телефон сообщил, что звонок завершён."
