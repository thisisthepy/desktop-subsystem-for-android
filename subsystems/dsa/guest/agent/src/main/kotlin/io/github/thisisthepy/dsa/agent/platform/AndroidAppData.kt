package io.github.thisisthepy.dsa.agent.platform

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.UserManager
import android.system.Os
import io.github.thisisthepy.dsa.agent.storage.AppData
import java.io.EOFException
import java.io.FileInputStream
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.concurrent.thread

/**
 * [AppData] over the package manager and the file system. The APKs under /data/app are readable
 * by every app that can see the package, as the agent can. What each check does ends with its
 * thread, which is there only while the host asks.
 */
class AndroidAppData(private val context: Context) : AppData {
    override fun whenUnlocked(ready: () -> Unit) {
        val once = AtomicBoolean(false)
        val begin = {
            if (once.compareAndSet(false, true)) thread(name = "dsa-data-check") { ready() }
        }
        val users = context.getSystemService(UserManager::class.java)
        if (users.isUserUnlocked) {
            begin()
            return
        }
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                context.unregisterReceiver(this)
                begin()
            }
        }
        context.registerReceiver(
            receiver,
            IntentFilter(Intent.ACTION_USER_UNLOCKED),
            Context.RECEIVER_NOT_EXPORTED,
        )
        // An unlock between the first look and the registration has no broadcast left to come.
        // The receiver then stays for nothing until the agent ends.
        if (users.isUserUnlocked) begin()
    }

    override fun fileSystem(): Long = Os.statvfs(DATA).f_fsid

    override fun installed(): Map<String, String> =
        context.packageManager.getInstalledApplications(0)
            .filter { it.sourceDir?.startsWith("$DATA/") == true }
            .associate { it.packageName to it.sourceDir }

    override fun read(path: String) {
        FileInputStream(path).use { file ->
            if (file.read(ByteArray(FIRST_BYTES)) <= 0) throw EOFException("$path is empty")
        }
    }

    private companion object {
        const val DATA = "/data"
        const val FIRST_BYTES = 4096
    }
}
