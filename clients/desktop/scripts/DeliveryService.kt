package app.sona.messenger

import android.app.AlarmManager
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.Uri
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.os.SystemClock
import android.provider.Settings

// SONA-DELIVERY — foreground service that keeps the app process (and with it the Rust
// delivery engine's authenticated WebSocket) alive while the app is backgrounded.
//
// v2 (docs/NOTIFICATIONS.md §4.5): the service no longer merely idles — every onStartCommand calls
// nativeStartHeadless, so a START_STICKY restart after an OEM kill actually BOOTS the
// Rust engine (auto-unlock → reconnect) instead of posting a "Connected" notification
// over a dead runtime (RC-1: the lying notification). The status text is bound to the
// engine's real connection state via setStatus and can no longer lie:
//   0 Connected · 1 Reconnecting… · 2 Delivery paused (locked) · 3 stopping.
//
// Started when a session unlocks (mode C/C+P), by the boot receiver, and by Android's
// sticky restart; stopped on lock and in push-only mode.
class DeliveryService : Service() {
  companion object {
    private const val CHANNEL = "delivery"
    private const val NOTIF_ID = 7001

    /// Engine-reported status code; re-posted into the notification on change.
    @Volatile private var status = 1 // starts as "Reconnecting…" until Rust reports

    // Ask for the Doze exemption at most once per process: Doze parks the network even
    // under a foreground service, which would silently break background delivery. The
    // system remembers a grant; a decline re-prompts only after an app restart.
    @Volatile private var askedBattery = false

    @JvmStatic
    fun start(ctx: Context) {
      startOnly(ctx)
      if (!askedBattery) {
        askedBattery = true
        requestUnrestrictedBattery(ctx)
      }
    }

    /// Without asking for anything: nobody is looking.
    fun startOnly(ctx: Context) {
      val i = Intent(ctx, DeliveryService::class.java)
      if (Build.VERSION.SDK_INT >= 26) ctx.startForegroundService(i) else ctx.startService(i)
    }

    /// The notification goes with the service: Android removes it as it takes the service
    /// down, which happens at once in the system but reaches onDestroy only later, on the
    /// main thread. A status posted in between (the socket closing right after a lock) is
    /// an ordinary notification nobody owns: "Reconnecting…" stayed up over a locked,
    /// stopped app until the next unlock. So the service counts as gone from here.
    @JvmStatic
    fun stop(ctx: Context) {
      synchronized(postLock) {
        status = 3
        running = false
      }
      ctx.stopService(Intent(ctx, DeliveryService::class.java))
    }

    /// Rust → truthful status text. Re-posts the persistent notification only while
    /// the service is running (notify with the same id is a cheap in-place update).
    @JvmStatic
    fun setStatus(ctx: Context, code: Int) {
      synchronized(postLock) {
        if (status == code) return
        status = code
        if (code == 3) return // stopping — no repost
        if (running) manager(ctx).notify(NOTIF_ID, buildNotification(ctx))
      }
    }

    /// The process is about to end although the service is meant to run: its activity was
    /// destroyed (a swipe out of recents), and the process goes with it. Called last thing.
    ///
    /// The system restarts the service by itself, after a second. But each end within a minute
    /// of the last start makes it wait four times as long — 4 s, 16 s, 64 s, 17 minutes — with
    /// nothing in the shade meanwhile: it takes the notification of a dead service down.
    /// The wait is for the *service*. The moment any component of the app starts its process,
    /// the system restarts the services that wait in it, whatever their time
    /// (`ActiveServices.attachApplicationLocked`). So does a push that arrives meanwhile, and so
    /// does this: one alarm, addressed to [BootReceiver].
    ///
    /// Only for an end the user caused. After a crash the growing wait is what it is meant to
    /// be, and nothing here shortens it.
    ///
    /// An alarm can be late (Doze, a phone that restricts the app), and a dead app can say
    /// nothing then. So what is true for as long as it takes is said now.
    @JvmStatic
    fun processEnding(ctx: Context) {
      if (!running) return
      try {
        val alarms = ctx.getSystemService(Context.ALARM_SERVICE) as AlarmManager
        // Under ten seconds an inexact alarm is not batched with others, and it needs no
        // permission; five is the shortest the system accepts.
        alarms.setAndAllowWhileIdle(
          AlarmManager.ELAPSED_REALTIME_WAKEUP, SystemClock.elapsedRealtime() + 5_000, comeBack(ctx)
        )
      } catch (t: Throwable) {
        android.util.Log.w("SonaDelivery", "no alarm to come back by", t)
      }
      try {
        // (With the vault closed what the shade says is as true without a process.)
        val text = if (status == 2 || status == 4) statusText() else CLOSED_TEXT
        manager(ctx).notify(CLOSED_ID, notification(ctx, text).setAutoCancel(true).build())
      } catch (_: Throwable) {
        // Not said, then: the service is back in seconds on most phones.
      }
    }

    private const val CLOSED_ID = 7004
    private const val CLOSED_TEXT =
      "Closed — reconnecting in the background. Open Sona to receive messages now."

    /// The service is up again: neither the alarm nor what was said in its place is needed.
    private fun cameBack(ctx: Context) {
      try {
        (ctx.getSystemService(Context.ALARM_SERVICE) as AlarmManager).cancel(comeBack(ctx))
      } catch (_: Throwable) {
        // It fires into a running service, which ignores it.
      }
      manager(ctx).cancel(CLOSED_ID)
    }

    private fun comeBack(ctx: Context): PendingIntent = PendingIntent.getBroadcast(
      ctx, CLOSED_ID,
      Intent(ctx, BootReceiver::class.java).setAction(BootReceiver.ACTION_COME_BACK),
      PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
    )

    /// Is the service up in this process?
    fun isRunning(): Boolean = running

    /// The service is up and its notification is ours to update. Written, and every post
    /// made, under [postLock].
    @Volatile private var running = false
    private val postLock = Any()

    private fun manager(ctx: Context) =
      ctx.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager

    /// Connectivity changed (NetworkMonitor): re-render the status text — the same
    /// engine code reads "Reconnecting…" with a network and "No network" without one.
    @JvmStatic
    fun refreshStatus(ctx: Context) {
      synchronized(postLock) {
        if (running && status != 3) manager(ctx).notify(NOTIF_ID, buildNotification(ctx))
      }
    }

    private fun statusText(): String = when {
      status == 0 -> "Connected — receiving messages"
      status == 2 -> "Delivery paused — unlock Sona to receive messages"
      // Locked, but a wake transport is registered and the process hold was kept (E-2), so
      // an incoming call still reaches this device. Said explicitly rather than folded into
      // the line above: the difference between these two states is whether the phone rings,
      // and §4.5 forbids being vague about exactly that.
      status == 4 -> "Locked — unlock for messages. Incoming calls will still ring."
      // Honest offline text: the OS presents no network (airplane mode, or the app's
      // Network permission revoked on GrapheneOS) — "Reconnecting…" would imply a
      // fixable fault. Reconnect resumes the instant a network appears (onAvailable
      // nudge), so no user action is suggested.
      !NetworkMonitor.online -> "No network — delivery resumes automatically"
      else -> "Reconnecting…"
    }

    private fun buildNotification(ctx: Context): Notification =
      notification(ctx, statusText()).setOngoing(true).build()

    private fun notification(ctx: Context, text: String): Notification.Builder {
      val open = PendingIntent.getActivity(
        ctx, 0, Intent(ctx, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE
      )
      val builder =
        if (Build.VERSION.SDK_INT >= 26) Notification.Builder(ctx, CHANNEL)
        else @Suppress("DEPRECATION") Notification.Builder(ctx)
      return builder
        .setSmallIcon(R.drawable.ic_stat_sona)
        .setContentTitle("Sona")
        .setContentText(text)
        .setContentIntent(open)
    }

    private fun requestUnrestrictedBattery(ctx: Context) {
      val pm = ctx.getSystemService(Context.POWER_SERVICE) as PowerManager
      if (pm.isIgnoringBatteryOptimizations(ctx.packageName)) return
      try {
        val i = Intent(
          Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
          Uri.parse("package:" + ctx.packageName)
        )
        i.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        ctx.startActivity(i)
      } catch (_: Exception) {
        // Some OEM builds hide this screen; delivery still works, just Doze-throttled.
      }
    }
  }

  /// Boot the Rust engine headless: auto-unlock (when enabled) and resume delivery.
  /// The engine drives the status text back through setStatus.
  private external fun nativeStartHeadless(dataDir: String)

  override fun onCreate() {
    super.onCreate()
    if (Build.VERSION.SDK_INT >= 26) {
      val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
      if (nm.getNotificationChannel(CHANNEL) == null) {
        nm.createNotificationChannel(
          NotificationChannel(
            CHANNEL,
            "Background delivery",
            // MIN: no sound, no status-bar icon on most builds — as quiet as a
            // foreground-service notification is allowed to be.
            NotificationManager.IMPORTANCE_MIN
          ).apply {
            description = "Keeps the encrypted connection open to receive messages and calls"
            setShowBadge(false)
          }
        )
      }
    }
  }

  /// This instance has been told to run. Main thread only.
  private var begun = false

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    begin()
    return START_STICKY
  }

  /// Swiping the task away must NOT stop the service — surviving that is its job.
  ///
  /// And it can be the only thing a restarted service is ever told. The swipe ends the
  /// process with its activity (`RunEvent::ExitRequested` in lib.rs), usually before this
  /// callback was acknowledged; the system then delivers it again to the restarted service,
  /// *instead of* the empty `onStartCommand` a sticky restart otherwise gets. Doing nothing
  /// here left the engine down — no message, no ring — under the dead process's
  /// "Connected — receiving messages", until the app was opened.
  override fun onTaskRemoved(rootIntent: Intent?) {
    if (begun) return // told to run already: the process the swipe is about to end, or outlives
    android.util.Log.i("SonaDelivery", "restarted after a swipe from recents")
    begin()
  }

  private fun begin() {
    begun = true
    synchronized(postLock) { running = true }
    val n = buildNotification(this)
    if (Build.VERSION.SDK_INT >= 34) {
      // targetSdk 34+: the type must be declared at startForeground time too.
      // specialUse (declared in the manifest with a PROPERTY_SPECIAL_USE_FGS_SUBTYPE
      // explanation) is the only type without a runtime time limit that fits
      // "hold a message-delivery socket without a push service" — and it is NOT in
      // Android 15's boot-time-restricted list (dataSync is).
      startForeground(NOTIF_ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
    } else {
      startForeground(NOTIF_ID, n)
    }
    cameBack(this)
    // The whole point of v2: a (re)start actually starts delivery. On a normal unlock
    // the engine is already running and this is a cheap no-op; after a sticky restart
    // it boots the engine, auto-unlocks, and reconnects (RC-1 fixed).
    Thread {
      try {
        nativeStartHeadless(dataDir.absolutePath)
      } catch (t: Throwable) {
        android.util.Log.e("SonaDelivery", "nativeStartHeadless failed", t)
      }
    }.start()
  }

  override fun onDestroy() {
    // A start the stop overtook set `running` again: whatever was posted since goes too.
    synchronized(postLock) {
      running = false
      manager(this).cancel(NOTIF_ID)
    }
    super.onDestroy()
  }

  override fun onBind(intent: Intent?): IBinder? = null
}
