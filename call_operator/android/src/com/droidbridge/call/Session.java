package com.droidbridge.call;

import android.media.AudioAttributes;
import android.media.AudioDeviceInfo;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioRecord;
import android.media.AudioTrack;
import android.os.SystemClock;

import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.EOFException;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.ArrayDeque;
import java.util.Arrays;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.TimeUnit;

final class Session {
    private static final int RATE = 24000, CHUNK = 960, MAX_FRAME = 96_000;
    private final AudioManager audio;
    private final DataInputStream input;
    private final DataOutputStream output;
    private final ArrayDeque<byte[]> replies = new ArrayDeque<>();
    private final ArrayBlockingQueue<byte[]> captured = new ArrayBlockingQueue<>(6);
    private volatile boolean taken, finished, interrupted, callEnded;
    private volatile String release = "UNMUTE_ON_PHONE_IF_NEEDED";
    private volatile String failure;
    private int queuedBytes;
    private AudioRecord caller;
    private AudioTrack phone, monitor;
    private AudioDeviceInfo headset;

    Session(AudioManager audio, DataInputStream input, DataOutputStream output) {
        this.audio = audio; this.input = input; this.output = output;
    }

    static void frame(DataOutputStream out, char type, String value) throws IOException {
        send(out, type, value.getBytes(StandardCharsets.UTF_8));
    }

    static void send(DataOutputStream out, char type, byte[] b) throws IOException {
        synchronized (out) {
            out.writeByte(type); out.writeInt(b.length); out.write(b); out.flush();
        }
    }

    private void controls() {
        try {
            while (!taken && !finished) {
                int type = input.readUnsignedByte(), length = input.readInt();
                if (type == 'T' && length == 0) { taken = true; return; }
                if (type == 'I' && length == 0) {
                    synchronized (replies) {
                        replies.clear(); queuedBytes = 0; interrupted = true;
                    }
                    continue;
                }
                if (type != 'A' || length < 2 || length > MAX_FRAME || (length & 1) != 0) {
                    failure = "INVALID_HOST_FRAME"; return;
                }
                byte[] chunk = new byte[length];
                input.readFully(chunk);
                synchronized (replies) {
                    if (queuedBytes + length > RATE * 2 * 4) { failure = "HOST_AUDIO_OVERRUN"; return; }
                    replies.add(chunk); queuedBytes += length;
                }
            }
        } catch (EOFException end) { taken = true; }
        catch (IOException lost) { taken = true; }
    }

    private void sendCapture() {
        try {
            while (!taken && !finished && failure == null) {
                byte[] b = captured.poll(50, TimeUnit.MILLISECONDS);
                synchronized (output) {
                    if (b != null && !finished && !taken) send(output, 'A', b);
                }
            }
        } catch (Exception lost) { taken = true; }
    }

    private void daemon(String name, Runnable task) {
        Thread thread = new Thread(task, name); thread.setDaemon(true); thread.start();
    }

    private AudioFormat format(int channels) {
        return new AudioFormat.Builder().setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                .setSampleRate(RATE).setChannelMask(channels).build();
    }

    private void open() throws Exception {
        headset = audio.getCommunicationDevice();
        if (!CallAudio.headset(headset) || !audio.isMicrophoneMute()) throw new SecurityException();
        AudioFormat out = format(AudioFormat.CHANNEL_OUT_MONO);
        AudioFormat in = format(AudioFormat.CHANNEL_IN_MONO);
        caller = (AudioRecord) CallAudio.invoke(AudioManager.class.getMethod(
                "getCallDownlinkExtractionAudioRecord", AudioFormat.class), audio, in);
        phone = (AudioTrack) CallAudio.invoke(AudioManager.class.getMethod(
                "getCallUplinkInjectionAudioTrack", AudioFormat.class), audio, out);
        monitor = new AudioTrack.Builder().setAudioAttributes(new AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_VOICE_COMMUNICATION)
                .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH).build()).setAudioFormat(out)
                .setTransferMode(AudioTrack.MODE_STREAM)
                .setBufferSizeInBytes(Math.max(CHUNK * 2, AudioTrack.getMinBufferSize(
                        RATE, AudioFormat.CHANNEL_OUT_MONO, AudioFormat.ENCODING_PCM_16BIT))).build();
        if (!monitor.setPreferredDevice(headset)) throw new IOException();
        caller.startRecording(); phone.play(); monitor.play();
        byte[] silence = new byte[CHUNK];
        long end = SystemClock.elapsedRealtime() + 1000;
        while (!taken && failure == null && sameHeadset() && audio.isMicrophoneMute()
                && SystemClock.elapsedRealtime() < end) {
            if (routed()) return;
            if (phone.write(silence, 0, CHUNK, AudioTrack.WRITE_NON_BLOCKING) < 0
                    || monitor.write(silence, 0, CHUNK, AudioTrack.WRITE_NON_BLOCKING) < 0) break;
            SystemClock.sleep(10);
        }
        throw new IOException();
    }

    private boolean sameHeadset() {
        AudioDeviceInfo d = audio.getCommunicationDevice();
        return d != null && headset.getId() == d.getId();
    }

    private boolean routed() {
        AudioDeviceInfo rx = caller.getRoutedDevice(), tx = phone.getRoutedDevice(), ear = monitor.getRoutedDevice();
        return rx != null && rx.getType() == AudioDeviceInfo.TYPE_TELEPHONY && rx.isSource()
                && tx != null && tx.getType() == AudioDeviceInfo.TYPE_TELEPHONY && tx.isSink()
                && ear != null && ear.getId() == headset.getId();
    }

    private void flushReply() {
        for (AudioTrack track : new AudioTrack[]{phone, monitor}) {
            track.pause(); track.flush(); track.play();
        }
    }

    private void watchCall(String callId) {
        try {
            while (!taken && !finished && failure == null) {
                if (!callId.equals(ActiveCall.id())) { callEnded = true; return; }
                SystemClock.sleep(350);
            }
        } catch (Exception failed) { failure = "CALL_STATE_UNAVAILABLE"; }
    }

    private void pump() throws Exception {
        byte[] readBuffer = new byte[CHUNK], reply = null;
        int tx = 0, ear = 0;
        while (!taken && !callEnded && failure == null) {
            if (!audio.isMicrophoneMute()) {
                release = "PHONE_UNMUTED"; taken = true; return;
            }
            if (audio.getMode() != AudioManager.MODE_IN_CALL) return;
            if (!sameHeadset() || !routed()) {
                failure = "AUDIO_ROUTE_CHANGED"; return;
            }
            int count = caller.read(readBuffer, 0, CHUNK, AudioRecord.READ_NON_BLOCKING);
            if (count < 0) { failure = "CALL_CAPTURE_LOST"; return; }
            if (count > 0 && !captured.offer(Arrays.copyOf(readBuffer, count))) {
                failure = "HOST_CAPTURE_BACKPRESSURE"; return;
            }
            synchronized (replies) {
                if (interrupted) {
                    reply = null; interrupted = false; flushReply();
                }
                if (reply == null && !replies.isEmpty()) {
                    reply = replies.remove(); queuedBytes -= reply.length; tx = 0; ear = 0;
                }
                if (reply != null && !taken && failure == null) {
                    int n = monitor.write(reply, ear, Math.min(CHUNK, reply.length-ear), AudioTrack.WRITE_NON_BLOCKING);
                    if (n < 0) { failure = "HEADSET_MONITOR_LOST"; return; }
                    ear += n;
                    int ahead = Math.max(0, ear - tx);
                    if (ahead > 0) {
                        n = phone.write(reply, tx, Math.min(CHUNK, ahead), AudioTrack.WRITE_NON_BLOCKING);
                        if (n < 0) { failure = "UPLINK_LOST"; return; }
                        tx += n;
                    }
                    if (tx == reply.length && ear == reply.length) reply = null;
                }
            }
            SystemClock.sleep(3);
        }
    }

    void run() throws IOException {
        try {
            daemon("call-local-controls", this::controls);
            String callId = ActiveCall.id();
            if (callId == null) { failure = "ONE_ACTIVE_CELLULAR_TEST_CALL_REQUIRED"; }
            else if (!taken && failure == null) {
                open();
                if (!taken && failure == null && callId.equals(ActiveCall.id())
                        && audio.getMode() == AudioManager.MODE_IN_CALL && sameHeadset() && routed()
                        && audio.isMicrophoneMute()) {
                    frame(output, 'R', "");
                    daemon("call-pcm-to-host", this::sendCapture);
                    daemon("call-lifetime", () -> watchCall(callId));
                    pump();
                }
            }
        } catch (Exception | LinkageError refused) {
            failure = "ROUTE_OR_SYSTEM_AUDIO_UNAVAILABLE";
        } finally {
            finished = true;
            for (AudioTrack track : new AudioTrack[]{phone, monitor}) {
                if (track != null) {
                    try { track.pause(); track.flush(); } catch (RuntimeException e) { /* closed */ }
                    try { track.release(); } catch (RuntimeException e) { /* closed */ }
                }
            }
            if (caller != null) {
                try { caller.stop(); } catch (RuntimeException e) { /* closed */ }
                try { caller.release(); } catch (RuntimeException e) { /* closed */ }
            }
            captured.clear();
            synchronized (replies) { replies.clear(); queuedBytes = 0; }
        }
        if (taken) frame(output, 'H', release);
        else if (failure != null) frame(output, 'E', failure);
        else frame(output, 'X', "");
    }
}
