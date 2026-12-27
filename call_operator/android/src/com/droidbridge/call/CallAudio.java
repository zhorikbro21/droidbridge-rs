package com.droidbridge.call;

import android.content.Context;
import android.content.pm.PackageManager;
import android.media.AudioDeviceInfo;
import android.media.AudioManager;
import android.net.LocalServerSocket;
import android.os.Build;
import android.os.Looper;
import android.os.Process;

import org.json.JSONObject;

import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;

public final class CallAudio {
    static final String INTERCEPT = "android.permission.CALL_AUDIO_INTERCEPTION";
    static final String CAPTURE = "android.permission.CAPTURE_AUDIO_OUTPUT";
    static final int SHELL_UID = 2000;

    static Object invoke(Method method, Object target, Object... args) throws Exception {
        try {
            return method.invoke(target, args);
        } catch (InvocationTargetException e) {
            Throwable cause = e.getCause();
            if (cause instanceof Exception) throw (Exception) cause;
            throw e;
        }
    }

    static Context shellContext() throws Exception {
        if (Process.myUid() != SHELL_UID) throw new SecurityException();
        if (Looper.getMainLooper() == null) Looper.prepareMainLooper();
        // An app_process entry point has no Application. Use the normal platform
        // bootstrap with ordinary access checks. No exemptions or alternate service.
        Class<?> framework = Class.forName("android.app.ActivityThread");
        Object thread = invoke(framework.getMethod("systemMain"), null);
        Context system = (Context) invoke(framework.getMethod("getSystemContext"), thread);
        Context context = system.createPackageContext("com.android.shell", 0);
        if (context.getApplicationInfo().uid != Process.myUid()) throw new SecurityException();
        return context;
    }

    static boolean headset(AudioDeviceInfo d) {
        return d != null && (d.getType() == AudioDeviceInfo.TYPE_BLUETOOTH_SCO
                || d.getType() == AudioDeviceInfo.TYPE_BLE_HEADSET);
    }

    static final class Device {
        final JSONObject info = new JSONObject();
        AudioManager audio;
        String reason = "FRAMEWORK_UNAVAILABLE";

        Device() throws Exception {
            info.put("sdk", Build.VERSION.SDK_INT);
            info.put("shell", Process.myUid() == SHELL_UID);
            info.put("ready", false);
            info.put("oneActivePstnCall", false);
            for (String field : new String[]{"interceptionPermission", "capturePermission",
                    "pstnInterceptable", "telephonyRx", "telephonyTx", "inCall", "headset", "muted"}) {
                info.put(field, JSONObject.NULL);
            }
            if (Process.myUid() != SHELL_UID) { reason = "REQUIRES_ADB_SHELL"; return; }
            if (!"bluejay".equals(Build.DEVICE)) { reason = "UNSUPPORTED_DEVICE"; return; }
            if (Build.VERSION.SDK_INT < 34) { reason = "UNSUPPORTED_ANDROID"; return; }
            try {
                Context context = shellContext();
                audio = context.getSystemService(AudioManager.class);
                boolean intercept = context.checkSelfPermission(INTERCEPT) == PackageManager.PERMISSION_GRANTED;
                boolean capture = context.checkSelfPermission(CAPTURE) == PackageManager.PERMISSION_GRANTED;
                info.put("interceptionPermission", intercept);
                info.put("capturePermission", capture);
                boolean rx = false, tx = false;
                for (AudioDeviceInfo d : audio.getDevices(AudioManager.GET_DEVICES_ALL)) {
                    if (d.getType() == AudioDeviceInfo.TYPE_TELEPHONY) {
                        rx |= d.isSource();
                        tx |= d.isSink();
                    }
                }
                info.put("telephonyRx", rx);
                info.put("telephonyTx", tx);
                boolean call = audio.getMode() == AudioManager.MODE_IN_CALL;
                boolean bt = headset(audio.getCommunicationDevice());
                boolean muted = audio.isMicrophoneMute();
                info.put("inCall", call);
                info.put("headset", bt);
                info.put("muted", muted);
                if (!intercept || !capture) { reason = "PERMISSION_DENIED"; return; }
                boolean capable = (Boolean) invoke(AudioManager.class.getMethod("isPstnCallAudioInterceptable"), audio);
                info.put("pstnInterceptable", capable);
                if (!capable) { reason = "PSTN_UNSUPPORTED"; return; }
                if (!rx || !tx) { reason = "TELEPHONY_PORTS_UNAVAILABLE"; return; }
                if (!call) { reason = "NO_ACTIVE_PSTN_TEST_CALL"; return; }
                if (ActiveCall.id() == null) { reason = "ONE_ACTIVE_CELLULAR_TEST_CALL_REQUIRED"; return; }
                info.put("oneActivePstnCall", true);
                if (!bt) { reason = "SELECT_BLUETOOTH_HEADSET"; return; }
                if (!muted) { reason = "MUTE_OPERATOR_MIC_IN_DIALER"; return; }
                info.put("ready", true);
                reason = "REQUIRES_MANUAL_TEST_CALL_CONFIRMATION";
            } catch (SecurityException denied) {
                reason = "PLATFORM_ACCESS_DENIED";
            } catch (ReflectiveOperationException unavailable) {
                reason = "PLATFORM_API_UNAVAILABLE";
            } catch (Exception | LinkageError unavailable) {
                reason = "FRAMEWORK_UNAVAILABLE";
            }
        }
    }

    public static void main(String[] args) {
        boolean probe = args.length == 1 && "probe".equals(args[0]);
        if (!probe && (args.length != 1 || !"serve".equals(args[0]))) System.exit(2);
        DataOutputStream output = new DataOutputStream(System.out);
        int exit = 1;
        LocalServerSocket lease = null;
        try {
            if (!probe) {
                try {
                    // Abstract name is device-wide, including multiple authorised ADB transports.
                    // Only binds the name; no connections are ever accepted.
                    lease = new LocalServerSocket("com.droidbridge.call.test.v1");
                } catch (IOException busy) {
                    Session.frame(output, 'E', "DEVICE_SESSION_ALREADY_IN_USE");
                    return;
                }
            }
            Device d = new Device();
            d.info.put("reason", d.reason);
            if (probe) {
                System.out.println(d.info.toString());
                exit = 0;
            } else if (!d.info.optBoolean("ready")) {
                Session.frame(output, 'E', d.reason);
            } else {
                new Session(d.audio, new DataInputStream(System.in), output).run();
                exit = 0;
            }
        } catch (Throwable e) {
            try {
                if (probe) System.out.println("{\"ready\":false,\"reason\":\"PROBE_FAILED\"}");
                else Session.frame(output, 'E', "AUDIO_SESSION_REJECTED");
            } catch (Exception disconnected) { /* parent closed the transport */ }
        } finally {
            if (lease != null) {
                try { lease.close(); } catch (IOException ignored) { }
            }
        }
        System.exit(exit);
    }
}
