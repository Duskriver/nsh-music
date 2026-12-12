package io.github.duskriver.nshmusic;

import android.content.Context;
import android.net.wifi.WifiManager;

/** Wi-Fi multicast reception for the native music room discovery daemon. */
public final class RoomDiscovery {
    private RoomDiscovery() {}

    public static WifiManager.MulticastLock acquire(Context context) {
        WifiManager wifi = context.getApplicationContext().getSystemService(WifiManager.class);
        if (wifi == null) {
            throw new IllegalStateException("Wi-Fi multicast is unavailable");
        }
        WifiManager.MulticastLock lock = wifi.createMulticastLock("nsh-music-room");
        lock.setReferenceCounted(false);
        lock.acquire();
        return lock;
    }
}
