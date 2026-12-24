package app.sona.messenger

import android.app.Activity
import android.content.ClipData
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.provider.OpenableColumns
import android.util.Log
import android.webkit.MimeTypeMap
import androidx.core.content.FileProvider
import java.io.File
import java.io.IOException
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap

/// SONA-PICKED — what was chosen in Android's photo picker, copied before the page hears of it
/// (injected by scripts/harden-android.sh, called by MainActivity.onActivityResult).
///
/// The picker answers with the address of a stand-in, a file the system makes up when it is
/// first opened and whose time of change is not settled at that moment. The webview may then
/// refuse that file for good (NotReadableError), which is what happened to the first picture
/// ever picked on a phone. A copy of our own is a plain file that nothing changes.
///
/// Only the photo picker's: a document chosen in the file dialog is handed on as it is.
object PickedFiles {
  private const val TAG = "SonaPicked"
  /// In the app's cache, which the FileProvider that wry declares may serve.
  private const val DIR = "picked"
  /// A copy is made of nothing larger (a long video, which the page turns down by its size).
  private const val MAX_BYTES = 64L * 1024 * 1024
  /// The page is told after this long at the latest. What is not copied by then (a picture that
  /// has to come from a cloud first) is handed on as the picker gave it.
  private const val WAIT_MS = 4_000L
  /// As long as the camera's pictures, [CaptureFiles]: the page reads what it is given at once.
  private const val KEEP_MS = 10 * 60_000L

  /// Have `answer` called on the main thread with `data`, or with one like it that names our
  /// copies. At once, unless there is something to copy.
  fun copied(activity: Activity, data: Intent?, answer: (Intent?) -> Unit) {
    val picked = try {
      data?.let(::addresses).orEmpty()
    } catch (_: Throwable) {
      emptyList()
    }
    if (data == null || picked.isEmpty()) return answer(data)
    val ctx = activity.applicationContext
    val copies = ConcurrentHashMap<Uri, Uri>()
    val main = Handler(Looper.getMainLooper())
    val told = java.util.concurrent.atomic.AtomicBoolean(false)
    val tell = Runnable {
      if (told.getAndSet(true)) return@Runnable
      if (copies.size < picked.size) Log.w(TAG, "copied ${copies.size} of ${picked.size}")
      answer(if (copies.isEmpty()) data else naming(data, copies))
    }
    main.postDelayed(tell, WAIT_MS)
    Thread {
      for (uri in picked) {
        if (told.get()) break
        try {
          copies[uri] = copy(ctx, uri, told::get)
        } catch (t: Throwable) {
          Log.w(TAG, "handed on as it is: ${t.javaClass.simpleName}")
        }
      }
      main.post(tell)
      main.postDelayed({ CaptureFiles.remove(ctx, KEEP_MS) }, KEEP_MS + 1_000)
    }.start()
  }

  /// Remove the copies made before `before` (ms). Off the main thread.
  fun remove(ctx: Context, before: Long) {
    File(ctx.cacheDir, DIR).listFiles { f -> f.lastModified() <= before }
      ?.forEach { it.deleteRecursively() }
  }

  private fun addresses(data: Intent): List<Uri> {
    val clip = data.clipData
    return (0 until (clip?.itemCount ?: 0)).mapNotNull { clip?.getItemAt(it)?.uri }
      .plus(listOfNotNull(data.data)).distinct().filter(::fromPicker)
  }

  /// `content://media/picker…`, with the user's number before the `@` for another profile's.
  private fun fromPicker(uri: Uri): Boolean =
    uri.scheme == "content" && uri.authority?.substringAfterLast('@') == "media" &&
      uri.pathSegments.firstOrNull()?.startsWith("picker") == true

  private fun naming(data: Intent, copies: Map<Uri, Uri>): Intent {
    fun ours(uri: Uri?): Uri? = uri?.let { copies[it] ?: it }
    val out = Intent(data)
    out.setDataAndType(ours(data.data), data.type)
    data.clipData?.let { clip ->
      val items = (0 until clip.itemCount).map { ClipData.Item(ours(clip.getItemAt(it).uri)) }
      out.clipData = ClipData(clip.description, items.first()).apply {
        items.drop(1).forEach(::addItem)
      }
    }
    return out
  }

  private fun copy(ctx: Context, uri: Uri, late: () -> Boolean): Uri {
    val resolver = ctx.contentResolver
    val dir = File(File(ctx.cacheDir, DIR), UUID.randomUUID().toString())
    if (!dir.mkdirs()) throw IOException("no folder")
    try {
      val out = File(dir, name(ctx, uri))
      resolver.openAssetFileDescriptor(uri, "r")!!.use { source ->
        val size = source.length // or UNKNOWN_LENGTH, -1
        if (size > MAX_BYTES) throw IOException("too large")
        var read = 0L
        source.createInputStream().use { from ->
          out.outputStream().use { to ->
            val buffer = ByteArray(256 * 1024)
            while (true) {
              val n = from.read(buffer)
              if (n < 0) break
              read += n
              if (read > MAX_BYTES || late()) throw IOException("too large, or too late")
              to.write(buffer, 0, n)
            }
          }
        }
        if (read == 0L || (size >= 0 && read != size)) throw IOException("cut short")
      }
      return FileProvider.getUriForFile(ctx, "${ctx.packageName}.fileprovider", out)
    } catch (t: Throwable) {
      dir.deleteRecursively()
      throw t
    }
  }

  /// The name the page will show and send, which also tells the webview the type.
  private fun name(ctx: Context, uri: Uri): String {
    val given = try {
      ctx.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
        ?.use { if (it.moveToFirst()) it.getString(0) else null }
    } catch (_: Throwable) {
      null
    }
    val name = (given ?: uri.lastPathSegment ?: "").replace(Regex("[/\\\\\\p{Cntrl}]"), "_")
      .trim('.', ' ').takeLast(100).ifEmpty { "picture" }
    if ('.' in name) return name
    val type = ctx.contentResolver.getType(uri)
    return name + (MimeTypeMap.getSingleton().getExtensionFromMimeType(type)?.let { ".$it" } ?: "")
  }
}
