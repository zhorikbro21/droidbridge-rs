package com.droidbridge.call;

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

final class ActiveCall {
    // Read only the live CallsManager/mCalls table, never the call event history.
    // Keep only the opaque Telecom call ID in memory; do not log any dump lines.
    private static final Pattern ROW = Pattern.compile(
            "\\[Call id=([A-Za-z0-9_-]+), state=ACTIVE, .*childs\\(0\\), has_parent\\(false\\).*voip=false.*");

    static String id() throws Exception {
        java.lang.Process proc = new ProcessBuilder("/system/bin/dumpsys", "-t", "1", "telecom").start();
        try (BufferedReader reader = new BufferedReader(new InputStreamReader(
                proc.getInputStream(), StandardCharsets.UTF_8))) {
            boolean inCalls = false;
            String found = null;
            String line;
            while ((line = reader.readLine()) != null) {
                if (!inCalls) {
                    inCalls = line.equals("  mCalls: ") || line.equals("  mCalls:");
                    continue;
                }
                if (!line.startsWith("    ")) return found;
                Matcher match = ROW.matcher(line.trim());
                if (found != null || !match.matches()) return null;
                found = match.group(1);
            }
            return null;
        } finally {
            proc.destroy();
        }
    }
}
