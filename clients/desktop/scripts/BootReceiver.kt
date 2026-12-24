package app.sona.messenger

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.UserManager
import org.json.JSONObject
import java.io.File

// SONA-NOTIFY — start background delivery after a reboot, and after an update of the app, which
// ends its process and brings nothing back (docs/NOTIFICATIONS.md §4.6); injected by
// scripts/harden-android.sh. Gated on:
//  * the user having unlocked the device once (Keystore keys are unavailable before
//    the first unlock — nothing useful can start earlier),
//  * a configured account existing (vault.bin), and
//  * a connection delivery mode ("c"/"cp" — push-only needs no service; the next
//    message wakes the app via FCM, which works from boot on its own).
// prefs.json is deliberately plaintext (it must be readable before unlock); reading
// the mode here leaks nothing.
//
// It also brings the service back after the app was swiped away (ACTION_COME_BACK, the alarm
// of DeliveryService.processEnding). That this process exists is most of it: the system
// restarts a service that waits for its restart along with its process. Asking for it as well
// is for one the system gave up on, where it lets us (the battery exemption), and it ends the
// growing wait.
class BootReceiver : BroadcastReceiver() {
  companion object {
    const val ACTION_COME_BACK = "app.sona.messenger.COME_BACK"
  }

  override fun onReceive(context: Context, intent: Intent) {
    val comeBack = intent.action == ACTION_COME_BACK
    if (!comeBack && intent.action != Intent.ACTION_BOOT_COMPLETED &&
      intent.action != Intent.ACTION_MY_PACKAGE_REPLACED
    ) {
      return
    }
    if (comeBack && DeliveryService.isRunning()) return
    val um = context.getSystemService(Context.USER_SERVICE) as UserManager
    if (!um.isUserUnlocked) return
    val dataDir = context.dataDir
    if (!File(dataDir, "vault.bin").exists()) return
    val mode = try {
      val prefs = File(dataDir, "prefs.json")
      if (prefs.exists()) JSONObject(prefs.readText()).optString("delivery_mode", "c") else "c"
    } catch (_: Exception) {
      "c"
    }
    if (mode == "p") return
    try {
      // (Without asking for the battery exemption: nobody is looking, and it is asked for once
      // in a process.)
      DeliveryService.startOnly(context)
    } catch (t: Throwable) {
      // Not allowed from the background here. (After a boot and an update it is; after a swipe
      // the system's own restart it is.)
      android.util.Log.i("SonaDelivery", "not started by ${intent.action}: $t")
    }
  }
}
