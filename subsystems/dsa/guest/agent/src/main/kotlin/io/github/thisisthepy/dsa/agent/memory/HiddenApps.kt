package io.github.thisisthepy.dsa.agent.memory

import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.Scheduler

/**
 * Trims the apps the user cannot see. On a phone the framework sends an app
 * TRIM_MEMORY_UI_HIDDEN when its UI goes to the background, and lower levels as it sinks; here
 * every task is a freeform window that stays "visible" to Android while its host window is
 * minimized, covered by other windows or on another virtual desktop, so the framework never
 * does. The host says which task windows the user can see (`TasksShown`) and whether any is
 * shown at all (`ScreenState`); an app none of whose tasks is seen is hidden.
 *
 * Once an app has been hidden for [HIDDEN_AFTER_MILLIS] it is sent TRIM_MEMORY_UI_HIDDEN, on
 * which its UI toolkit and ART let their caches go, and once it has been hidden for
 * [BACKGROUND_AFTER_MILLIS] it is sent TRIM_MEMORY_BACKGROUND. Each is sent once in a spell of
 * being hidden; when the app is seen again nothing is undone. The host pages out what an app does
 * not touch by itself; this reaches what only the app can let go of.
 *
 * Each app that goes out of sight is logged once for that spell (`<package> is out of the user's
 * sight`), so a log shows the host's word arrived before any trim.
 *
 * An app playing audio (a player of it is started; a paused player, which video apps and games
 * keep for as long as they run, is not playing) or running a foreground service is doing work the
 * user asked for. It is sent TRIM_MEMORY_UI_HIDDEN all the same, which only lets go of what it
 * holds to draw, but not TRIM_MEMORY_BACKGROUND. An app whose state cannot be looked up counts as
 * busy. A busy app is looked at again when Android says a player started, paused or stopped, or
 * an app's foreground services changed ([followBusy]); nothing looks while nothing changes. The
 * agent itself is never trimmed.
 *
 * Not thread safe: every method runs on the agent's scheduler thread.
 */
class HiddenApps(
    private val port: AppMemoryPort,
    private val scheduler: Scheduler,
    private val log: Log,
    private val clock: () -> Long,
    private val playing: () -> Set<String>,
    private val hasForegroundService: (String) -> Boolean,
    private val ownPackage: String,
    /**
     * Calls its argument, on any thread, whenever what [playing] or [hasForegroundService] says
     * may have changed. Asked once, when an app is first kept busy.
     */
    private val followBusy: (changed: () -> Unit) -> Unit,
) {
    /** How far a hidden app's trims have gone, and why the last one waits. */
    private class Hidden(val since: Long, var sent: TrimLevel? = null, var keptFor: String? = null)

    private var tasks: Map<Int, String> = emptyMap()
    private var seenTasks: Set<Int>? = null

    /** The tasks there were when the host last said which can be seen. */
    private var answeredFor: Set<Int> = emptySet()
    private var screenOn = true
    private val hidden = HashMap<String, Hidden>()
    private var following = false
    private var busyLookPosted = false

    /** Takes the app of each task the host is told of, by task. */
    fun tasks(byTask: Map<Int, String>) {
        tasks = byTask
        follow()
    }

    /** Takes the tasks whose window the user can see now. */
    fun shown(taskIds: Set<Int>) {
        seenTasks = taskIds
        answeredFor = tasks.keys
        follow()
    }

    /** Takes whether the host shows any task window. */
    fun screen(on: Boolean) {
        screenOn = on
        follow()
    }

    private fun follow() {
        val now = clock()
        val packages = tasks.values.filter { it.isNotEmpty() && it != ownPackage }.toSet()
        val seen = when {
            !screenOn -> emptySet()
            // A task newer than the host's last word is opening its window: seen until the host
            // says otherwise. Counted hidden, a reopened app was logged out of sight as its
            // window opened, and trimmed if the host's word came late.
            else -> seenTasks?.let { ids ->
                tasks.filterKeys { it in ids || it !in answeredFor }.values.toSet()
            } ?: packages
        }
        val nowHidden = packages - seen
        hidden.keys.retainAll(nowHidden)
        for (packageName in nowHidden) {
            if (packageName in hidden) continue
            hidden[packageName] = Hidden(now)
            val why = if (!screenOn) "no task window is shown" else "the host says none of its windows can be seen"
            log.info(
                "$packageName is out of the user's sight ($why); it is sent TRIM_MEMORY_UI_HIDDEN after " +
                    "${HIDDEN_AFTER_MILLIS / 1000} s, and TRIM_MEMORY_BACKGROUND after " +
                    "${BACKGROUND_AFTER_MILLIS / 1000} s unless it plays audio or runs a foreground service",
            )
            scheduler.postDelayed(HIDDEN_AFTER_MILLIS) { check() }
            scheduler.postDelayed(BACKGROUND_AFTER_MILLIS) { check() }
        }
    }

    /** Sends each hidden app the trims that are due. */
    private fun check() {
        val now = clock()
        for ((packageName, state) in hidden.entries.sortedBy { it.key }) {
            val hiddenFor = now - state.since
            if (state.sent == null && hiddenFor >= HIDDEN_AFTER_MILLIS) {
                trim(packageName, state, TrimLevel.HIDDEN, hiddenFor)
            }
            if (state.sent != TrimLevel.HIDDEN || hiddenFor < BACKGROUND_AFTER_MILLIS) continue
            val busy = busy(packageName)
            if (busy != null && state.keptFor != busy) {
                log.info("kept hidden $packageName from TRIM_MEMORY_BACKGROUND: $busy")
            }
            state.keptFor = busy
            if (busy == null) trim(packageName, state, TrimLevel.BACKGROUND, hiddenFor) else followBusyApps()
        }
    }

    /** Sends the trim once, whatever comes of it: the activity manager's reason is logged. */
    private fun trim(packageName: String, state: Hidden, level: TrimLevel, hiddenFor: Long) {
        state.sent = level
        val name = if (level == TrimLevel.BACKGROUND) "TRIM_MEMORY_BACKGROUND" else "TRIM_MEMORY_UI_HIDDEN"
        try {
            port.trim(packageName, level)
            log.info("sent $packageName, which the user has not seen for ${hiddenFor / 1000} s, $name")
        } catch (e: Exception) {
            log.warn("the activity manager did not send $packageName $name", e)
        }
    }

    /**
     * Has Android tell of the changes that end an app's being busy, from the first time one is
     * kept. A change between the look that found it busy and the start of the following is looked
     * at once more.
     */
    private fun followBusyApps() {
        if (following) return
        following = true
        try {
            followBusy { scheduler.post(::busyChanged) }
        } catch (e: Exception) {
            log.warn("could not follow the apps' players and foreground services", e)
        }
        scheduler.post(::busyChanged)
    }

    /** A player or an app's foreground services changed: a hidden app kept busy is looked at. */
    private fun busyChanged() {
        if (hidden.values.none { it.keptFor != null } || busyLookPosted) return
        busyLookPosted = true
        scheduler.post {
            busyLookPosted = false
            check()
        }
    }

    /** Why [packageName] is not to be sent the background level now, or null. */
    private fun busy(packageName: String): String? {
        val sounding = try {
            packageName in playing()
        } catch (e: Exception) {
            true
        }
        if (sounding) return "it plays audio"
        val working = try {
            hasForegroundService(packageName)
        } catch (e: Exception) {
            true
        }
        return if (working) "it runs a foreground service" else null
    }

    companion object {
        /** How long an app stays hidden before TRIM_MEMORY_UI_HIDDEN: past a quick look elsewhere. */
        const val HIDDEN_AFTER_MILLIS = 10_000L

        /** How long an app stays hidden before TRIM_MEMORY_BACKGROUND. */
        const val BACKGROUND_AFTER_MILLIS = 2 * 60_000L
    }
}
