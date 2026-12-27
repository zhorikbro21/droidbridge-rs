"""DroidBridge desktop operator for one already answered Android call."""

import argparse
import asyncio
from contextlib import suppress
import os
import queue
import threading
import tkinter as tk
from pathlib import Path
from tkinter import filedialog, messagebox, ttk

from phone_link import Phone, PhoneError, Session, devices


REASONS = {
    "NO_ACTIVE_PSTN_TEST_CALL": "Можно принять тестовый звонок по SIM.",
    "SELECT_BLUETOOTH_HEADSET": "В окне звонка на Pixel выбери Edifier для разговора.",
    "MUTE_OPERATOR_MIC_IN_DIALER": "Отключи микрофон в окне звонка на Pixel, затем запусти пробу.",
    "ONE_ACTIVE_CELLULAR_TEST_CALL_REQUIRED": "Нужен один уже принятый звонок по SIM.",
    "PLATFORM_API_UNAVAILABLE": "Эта сборка Android не предоставляет требуемый системный интерфейс.",
    "PLATFORM_ACCESS_DENIED": "Android отклонил доступ к аудио звонка.",
    "PSTN_UNSUPPORTED": "На телефоне недоступна маршрутизация звука сотового звонка.",
    "REQUIRES_MANUAL_TEST_CALL_CONFIRMATION": "Предварительные условия выполнены.",
    "ROUTE_OR_SYSTEM_AUDIO_UNAVAILABLE": "Не удалось подтвердить звук гарнитуры и сотового звонка.",
    "AUDIO_ROUTE_CHANGED": "Телефон сменил звуковое устройство.",
    "UNSUPPORTED_DEVICE": "Эта сборка проверяет маршрут на Pixel 6a.",
}


def diagnostic(info):
    labels = (("pstnInterceptable", "телефонный аудиоканал"), ("inCall", "активный звонок"),
              ("headset", "гарнитура для звонка"), ("muted", "микрофон отключён"))
    def answer(value):
        return {True: "да", False: "нет", None: "неизвестно"}.get(value, "неизвестно")
    states = [f"{label} — {answer(info.get(key))}" for key, label in labels]
    detail = str(info.get("reason") or "")[:220]
    detail = REASONS.get(detail, detail)
    return f"Android API {info.get('sdk', '?')} · " + " · ".join(states) + (f"\n{detail}" if detail else "")


class Panel:
    def __init__(self, root, adb, preferred):
        self.root = root
        self.adb = adb
        self.preferred = preferred
        self.events = queue.SimpleQueue()
        self.loop = asyncio.new_event_loop()
        self.thread = threading.Thread(target=self.loop.run_forever, daemon=True)
        self.thread.start()
        self.session = None  # accessed on the asyncio thread only
        self.phase = "idle"
        self.closing = False
        self.targets = {}
        self.facts = ""
        root.title("DroidBridge · Голосовой оператор")
        root.minsize(560, 370)
        root.columnconfigure(0, weight=1)
        root.rowconfigure(0, weight=1)
        box = ttk.Frame(root, padding=20)
        box.grid(sticky="nsew")
        box.columnconfigure(1, weight=1)
        ttk.Label(box, text="Оператор доставки", font=("Segoe UI", 16, "bold")).grid(
            row=0, column=0, columnspan=3, sticky="w", pady=(0, 12))
        ttk.Label(box, text="Телефон").grid(row=1, column=0, sticky="w")
        self.device = ttk.Combobox(box, state="readonly", width=37)
        self.device.grid(row=1, column=1, sticky="ew", padx=8)
        self.refresh = ttk.Button(box, text="Обновить", command=self.refresh_devices)
        self.refresh.grid(row=1, column=2)
        ttk.Label(box, text="API-ключ").grid(row=2, column=0, sticky="w", pady=8)
        self.key = ttk.Entry(box, show="•")
        self.key.grid(row=2, column=1, columnspan=2, sticky="ew", padx=(8, 0))
        ttk.Label(box, text="Можно использовать OPENAI_API_KEY. Для пробы со звуком ключ не нужен.",
                  wraplength=480).grid(row=3, column=0, columnspan=3, sticky="w")
        actions = ttk.Frame(box)
        actions.grid(row=4, column=0, columnspan=3, sticky="ew", pady=(16, 10))
        self.buttons = []
        for title, mode in (("Проверить Pixel", "probe"), ("Тестовый звук", "tone"),
                            ("Начать GPT-Live", "live")):
            b = ttk.Button(actions, text=title, command=lambda m=mode: self.start(m))
            b.pack(side="left", padx=(0, 7))
            self.buttons.append(b)
        self.take_button = ttk.Button(box, text="Беру разговор   ·   F8", command=self.take)
        self.take_button.grid(row=5, column=0, columnspan=3, sticky="ew", ipady=4)
        self.level = ttk.Progressbar(box, maximum=100)
        self.level.grid(row=6, column=1, columnspan=2, sticky="ew", padx=(8, 0), pady=12)
        ttk.Label(box, text="Голос клиента").grid(row=6, column=0, sticky="w")
        self.status = tk.StringVar(value="Ищу подключённые телефоны…")
        ttk.Label(box, textvariable=self.status, wraplength=520).grid(row=7, column=0, columnspan=3, sticky="w")
        self.draft = tk.StringVar()
        self.draft_row = ttk.Label(box, textvariable=self.draft, wraplength=520)
        self.draft_row.grid(row=8, column=0, columnspan=3, sticky="w", pady=(8, 0))
        self.menu_button = ttk.Button(box, text="Загрузить сведения о меню…", command=self.load_menu)
        self.menu_button.grid(row=9, column=0, columnspan=3, sticky="w", pady=(6, 0))
        root.bind("<F8>", lambda _: self.take())
        root.protocol("WM_DELETE_WINDOW", self.close)
        self.refresh_devices()
        self.pump()

    def report(self, key, value):
        self.events.put((key, value))

    def controls(self, phase):
        self.phase = phase
        for widget in [self.refresh, *self.buttons, self.key, self.menu_button]:
            widget.configure(state="normal" if phase == "idle" else "disabled")
        self.device.configure(state="readonly" if phase == "idle" else "disabled")
        self.take_button.configure(state="normal" if phase == "call" else "disabled")

    def load_menu(self):
        path = filedialog.askopenfilename(title="Подтверждённые сведения ресторана",
                                          filetypes=[("Текст UTF-8", "*.txt")], parent=self.root)
        if not path:
            return
        try:
            with open(path, encoding="utf-8-sig") as stream:
                value = stream.read(401).strip()
            if len(value) > 400:
                raise ValueError
        except (OSError, ValueError):
            self.status.set("Выбери текст UTF-8 длиной до 400 знаков, например часы выдачи и условия доставки.")
            return
        self.facts = value
        self.status.set("Сведения для GPT-Live загружены: " + Path(path).name)

    def refresh_devices(self):
        self.controls("checking")
        async def work():
            try:
                self.report("devices", await devices(self.adb))
            except (PhoneError, OSError, TimeoutError):
                self.report("devices", [])
            finally:
                self.report("idle", None)
        asyncio.run_coroutine_threadsafe(work(), self.loop)

    def start(self, mode):
        serial = self.targets.get(self.device.get())
        if self.phase != "idle" or not serial:
            self.status.set("Выбери телефон, доступный через ADB.")
            return
        key = self.key.get().strip()
        if mode == "live" and not (key or os.environ.get("OPENAI_API_KEY")):
            self.status.set("Для GPT-Live нужен проектный API-ключ OpenAI.")
            return
        if mode != "probe":
            detail = ("Уже принятый тестовый звонок будет передан в OpenAI. Сессия тарифицируется."
                      if mode == "live" else "Собеседник услышит три тестовых сигнала.")
            if not messagebox.askokcancel("Подключиться к этому звонку?",
                    detail + "\nВыбери Edifier и выключи микрофон в окне звонка на Pixel. "
                    "Чтобы взять разговор, там же включи микрофон.\nПродолжить с согласия собеседника?",
                    parent=self.root):
                return
        self.controls("checking" if mode == "probe" else "call")
        self.status.set("Проверяю телефонный аудиоканал…")
        self.draft.set("")
        self.level["value"] = 0
        asyncio.run_coroutine_threadsafe(self.work(mode, serial, key, self.facts), self.loop)

    async def work(self, mode, serial, key, facts):
        phone = Phone(self.adb, serial)
        voice = None
        try:
            if mode == "probe":
                self.report("state", diagnostic(await phone.probe()))
            else:
                self.session = Session(phone, self.report)
                if mode == "live":
                    from openai_live import LiveVoice
                    voice = LiveVoice(api_key=key or None, owner_context=facts)
                await self.session.run(voice)
                self.report("state", self.session.reason or "Голосовой оператор отключён от звонка.")
        except (PhoneError, OSError, TimeoutError, asyncio.IncompleteReadError, ImportError) as exc:
            if isinstance(exc, PhoneError):
                msg = REASONS.get(str(exc), str(exc))
            elif isinstance(exc, ImportError):
                msg = "Для GPT-Live установи зависимости из requirements-live.txt."
            elif isinstance(exc, TimeoutError):
                msg = "Телефон не ответил вовремя."
            else:
                msg = "Связь с аудиомодулем потеряна."
            self.report("state", msg + (" Проверь звук и микрофон на Pixel." if mode != "probe" else ""))
        except Exception as exc:
            # LiveVoiceError deliberately carries a sanitized UI message.
            message = str(exc) if type(exc).__name__ == "LiveVoiceError" else "Ошибка голосового сеанса."
            self.report("state", message + " Проверь звук на Pixel.")
        finally:
            await phone.close()
            if voice and voice.draft_text:
                self.report("draft", "Слова гостя · " + voice.draft_text[-700:])
            self.session = None
            self.report("idle", None)

    def take(self):
        if self.phase != "call":
            return
        self.controls("taking")
        self.status.set("Отключаю ИИ от телефона…")
        def command():
            if self.session:
                self.session.take()
        self.loop.call_soon_threadsafe(command)

    def close(self):
        if self.phase != "idle":
            self.closing = True
            self.take()
            return
        self.loop.call_soon_threadsafe(self.loop.stop)
        self.root.destroy()

    def pump(self):
        while True:
            try:
                kind, value = self.events.get_nowait()
            except queue.Empty:
                break
            if kind == "devices":
                self.targets = {f"{model or 'Android'}   ({serial})": serial for serial, model in value}
                choices = list(self.targets)
                self.device["values"] = choices
                chosen = next((k for k, v in self.targets.items() if v == self.preferred), None)
                self.device.set(chosen or "")
                self.status.set("Выбери телефон и нажми «Проверить Pixel»." if choices else
                                "Нет подключённого телефона. Проверь ADB и разрешение на Pixel.")
            elif kind == "idle":
                self.controls("idle")
                self.level["value"] = 0
                if self.closing:
                    self.close()
                    return
            elif kind == "level":
                self.level["value"] = value
            elif kind == "draft":
                self.draft.set(value)
            elif kind == "state":
                self.status.set(value)
        self.root.after(40, self.pump)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--adb", default="adb")
    parser.add_argument("--serial")
    args = parser.parse_args()
    root = tk.Tk()
    Panel(root, args.adb, args.serial)
    root.mainloop()
