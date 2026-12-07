package com.aspi.splits_coach

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

class MorningBootReceiver : BroadcastReceiver() {
  override fun onReceive(context: Context, intent: Intent?) {
    val action = intent?.action ?: return
    if (action == Intent.ACTION_BOOT_COMPLETED || action == Intent.ACTION_MY_PACKAGE_REPLACED) {
      MorningReadinessWorker.ensureChannel(context)
      MorningReadinessWorker.schedulePeriodic(context)
    }
  }
}
