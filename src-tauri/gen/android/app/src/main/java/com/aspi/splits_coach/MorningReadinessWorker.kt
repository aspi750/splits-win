package com.aspi.splits_coach

import android.Manifest
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.NetworkType
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONObject

class MorningReadinessWorker(
  context: Context,
  params: WorkerParameters,
) : CoroutineWorker(context, params) {

  override suspend fun doWork(): Result = withContext(Dispatchers.IO) {
    try {
      System.loadLibrary("splits_win_lib")
      val rawJson = nativeRunMorningCheck(applicationContext.filesDir.absolutePath, false)
      val payload = JSONObject(rawJson)
      val shouldNotify = payload.optBoolean("should_notify", false)
      val reason = payload.optString("reason", "")
      Log.i("SplitsMorningWorker", "morning check complete shouldNotify=$shouldNotify reason=$reason")
      if (shouldNotify) {
        val title = payload.optString("title", "Splits Coach Readiness")
        val body = payload.optString("body", "Open Today tab to view your daily briefing.")
        postNotification(applicationContext, title, body)
      }
      Result.success()
    } catch (t: Throwable) {
      Log.e("SplitsMorningWorker", "morning readiness worker failed: ${t.message}", t)
      Result.success()
    }
  }

  companion object {
    const val CHANNEL_ID = "splits_morning_readiness"
    const val WORK_NAME = "splits_morning_readiness_poll"
    const val NOTIFICATION_ID = 3101
    const val EXTRA_OPEN_TAB = "splits_open_tab"

    @JvmStatic
    external fun nativeRunMorningCheck(filesDir: String, force: Boolean): String

    fun ensureChannel(context: Context) {
      if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
      val manager = context.getSystemService(NotificationManager::class.java) ?: return
      val existing = manager.getNotificationChannel(CHANNEL_ID)
      if (existing != null) return
      val channel = NotificationChannel(
        CHANNEL_ID,
        "Morning Readiness",
        NotificationManager.IMPORTANCE_HIGH,
      ).apply {
        description = "Daily Garmin readiness verdict and prescribed session"
      }
      manager.createNotificationChannel(channel)
    }

    fun schedulePeriodic(context: Context) {
      val constraints = Constraints.Builder()
        .setRequiredNetworkType(NetworkType.CONNECTED)
        .build()
      val request = PeriodicWorkRequestBuilder<MorningReadinessWorker>(15, TimeUnit.MINUTES)
        .setConstraints(constraints)
        .build()
      WorkManager.getInstance(context).enqueueUniquePeriodicWork(
        WORK_NAME,
        ExistingPeriodicWorkPolicy.KEEP,
        request,
      )
    }

    fun cancelScheduled(context: Context) {
      WorkManager.getInstance(context).cancelUniqueWork(WORK_NAME)
    }

    fun postNotification(context: Context, title: String, body: String) {
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
        val granted = ContextCompat.checkSelfPermission(
          context,
          Manifest.permission.POST_NOTIFICATIONS,
        ) == PackageManager.PERMISSION_GRANTED
        if (!granted) {
          Log.w("SplitsMorningWorker", "POST_NOTIFICATIONS not granted; skipping notification")
          return
        }
      }
      ensureChannel(context)
      val launchIntent = Intent(context, MainActivity::class.java).apply {
        flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        putExtra(EXTRA_OPEN_TAB, "today")
      }
      val pendingIntent = PendingIntent.getActivity(
        context,
        NOTIFICATION_ID,
        launchIntent,
        PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
      )
      val notification = NotificationCompat.Builder(context, CHANNEL_ID)
        .setSmallIcon(R.mipmap.ic_launcher)
        .setContentTitle(title)
        .setContentText(body)
        .setStyle(NotificationCompat.BigTextStyle().bigText(body))
        .setPriority(NotificationCompat.PRIORITY_HIGH)
        .setAutoCancel(true)
        .setContentIntent(pendingIntent)
        .build()
      NotificationManagerCompat.from(context).notify(NOTIFICATION_ID, notification)
    }
  }
}
