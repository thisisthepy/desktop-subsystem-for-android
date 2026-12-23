package io.github.thisisthepy.dsa.agent.storage

import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.control.v1.DataChecked
import io.github.thisisthepy.dsa.control.v1.Envelope

/** The data Android is running on, as the agent looks at it. */
interface AppData {
    /**
     * Calls [ready] once the user's storage is unlocked, at once when it is, on a thread that
     * may read files.
     */
    fun whenUnlocked(ready: () -> Unit)

    /** The ID of the file system /data is on. */
    fun fileSystem(): Long

    /** The apps the user installed, by package name, each with its APK on /data. */
    fun installed(): Map<String, String>

    /** Reads the start of the file at [path], and fails when it is empty or cannot be read. */
    fun read(path: String)

    companion object {
        val NONE = object : AppData {
            override fun whenUnlocked(ready: () -> Unit) = Unit
            override fun fileSystem() = 0L
            override fun installed(): Map<String, String> = emptyMap()
            override fun read(path: String) = Unit
        }
    }
}

/**
 * Answers the host's CheckData: once the user's storage is unlocked, the agent reads the start
 * of each installed app's APK from /data and says which file system it is on, or what could not
 * be read. The host asks only until Android has opened its data once, so a usual boot does
 * nothing here.
 */
class DataCheck(
    private val data: AppData,
    private val send: (ByteArray) -> Boolean,
    private val log: Log,
) {
    /** Takes a CheckData frame. False for any other frame. */
    fun handle(envelope: Envelope): Boolean {
        if (envelope.bodyCase != Envelope.BodyCase.CHECK_DATA) return false
        try {
            data.whenUnlocked(::answer)
        } catch (e: Exception) {
            log.warn("could not wait for the user's storage to be unlocked", e)
        }
        return true
    }

    private fun answer() {
        val checked = DataChecked.newBuilder()
        try {
            checked.fileSystem = data.fileSystem()
            val apps = data.installed()
            for ((name, path) in apps) {
                try {
                    data.read(path)
                } catch (e: Exception) {
                    // An app that was updated or removed meanwhile left the path it had.
                    if (data.installed()[name] != path) continue
                    throw IllegalStateException("$name: ${e.message ?: e.javaClass.simpleName}", e)
                }
            }
            checked.apps = apps.size
        } catch (e: Exception) {
            log.warn("the data could not be read", e)
            checked.problem = e.message ?: e.javaClass.simpleName
        }
        send(Envelope.newBuilder().setDataChecked(checked).build().toByteArray())
    }
}
