package io.github.thisisthepy.dsa.agent.input

import android.view.KeyEvent
import android.view.MotionEvent
import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.control.v1.CapturedPointer
import io.github.thisisthepy.dsa.control.v1.Envelope

/**
 * The framework's pointer capture, as the agent hears of it and asks of it.
 *
 * The framework's input manager tells the agent each time a window gains or loses pointer capture
 * (View.requestPointerCapture), with the window's input token and the uid of its app; the agent
 * gives the token back to end a capture the host lets go of.
 */
interface PointerCaptureWindows {
    /**
     * Calls [listener] each time a window gains or loses capture, on any thread, from now on.
     * False when the agent cannot hear of it.
     */
    fun watch(listener: CaptureListener): Boolean

    /**
     * Ends the capture of the window [token] names, as its app would by asking for
     * POINTER_CAPTURE_MODE_UNCAPTURED, so the app is told (View.onPointerCaptureChange). False
     * when the framework could not be asked.
     */
    fun release(token: Any): Boolean

    /** The uid an installed package's app runs as; null when it is not installed. */
    fun uidOf(packageName: String): Int?

    companion object {
        /** Hears of no capture, so no task ever holds one. */
        val NONE = object : PointerCaptureWindows {
            override fun watch(listener: CaptureListener) = false

            override fun release(token: Any) = false

            override fun uidOf(packageName: String): Int? = null
        }
    }
}

/** A window, named by its input token, gained ([captured]) or lost pointer capture. */
fun interface CaptureListener {
    fun changed(token: Any, captured: Boolean, uid: Int)
}

/**
 * Pointer capture of the guest's tasks, between the framework and the host.
 *
 * - The framework says a window gained capture ([changed]). Android grants it only to the focused
 *   window, so it is in the focused task, whose app runs as the uid that asked. The agent's word
 *   of the focus can trail the framework's by a moment, so when the task it takes as focused is
 *   another app's, the task of the asking app is the one, when the host was told of exactly one.
 *   The agent notes the window and the task, and tells the host PointerCapture with `captured`
 *   set. The host then hides its pointer over the task's
 *   window, keeps it there, and sends the mouse's own motion as CapturedPointer.
 * - The framework says the window lost capture: the app let go, or the guest's focus moved, which
 *   ends it in Android. The agent tells the host PointerCapture with `captured` clear and forgets
 *   the window.
 * - The host lets go ([hostReleased]): its window lost the focus, was minimized or closed. The
 *   agent ends the window's capture as Android does when a window loses the focus, so the app is
 *   told; the framework then says the window lost it, as above.
 * - The host's CapturedPointer ([handle]) goes to the guest's mouse ([GuestMouse.captured]) as
 *   its relative motion, its buttons and its wheels. The framework's input reader reports a
 *   mouse as captured while a window holds capture (CursorInputMapper in its relative mode,
 *   SOURCE_MOUSE_RELATIVE with AXIS_RELATIVE_X and AXIS_RELATIVE_Y), and hands its events to
 *   the capturing view's onCapturedPointerEvent, from the mouse as their device. The back and
 *   forward buttons are Back and Forward keys, as the reader makes them. A CapturedPointer for
 *   a task that does not hold capture is dropped.
 *
 * [changed] and [hostReleased] are called on the agent's thread, which reads the focused task;
 * [handle] on the input thread. What the two share is kept under one lock.
 */
class PointerCapture(
    /** The guest's mouse, which the captured mouse moves. Called on the input thread. */
    private val mouse: GuestMouse,
    private val windows: PointerCaptureWindows,
    /** The task that has the guest's input focus; null when none. Read on the agent's thread. */
    private val focusedTask: () -> Int?,
    /** The tasks the host was told about. Read on the agent's thread. */
    private val tasks: () -> Collection<Int> = { emptyList() },
    /** The package of a task the host was told about. Read on the agent's thread. */
    private val packageOf: (Int) -> String? = { null },
    private val send: (ByteArray) -> Unit,
    private val log: Log,
    /**
     * A captured mouse's back or forward button went down or up in task `taskId`: the key code
     * (KEYCODE_BACK or KEYCODE_FORWARD) and whether it is down. Called on the input thread.
     */
    private val onNavigationKey: (taskId: Int, keyCode: Int, down: Boolean) -> Unit = { _, _, _ -> },
) {
    /** The window that holds capture, its task and its app's uid. */
    private class Held(val token: Any, val taskId: Int, val uid: Int)

    private val lock = Any()

    /** Guarded by [lock]. */
    private var held: Held? = null

    /**
     * How many captures began, guarded by [lock]: the input thread starts its navigation
     * buttons afresh with each.
     */
    private var generation = 0

    // The input thread's own: the captured mouse's back and forward buttons as last seen.
    private var seenGeneration = -1
    private var navigation = 0

    /** The task that holds capture; null when none. */
    fun captureTask(): Int? = synchronized(lock) { held?.taskId }

    /** Starts hearing of captures; each is handed to [post], for the agent's thread. */
    fun start(post: (() -> Unit) -> Unit) {
        val listening = try {
            windows.watch { token, captured, uid -> post { changed(token, captured, uid) } }
        } catch (e: Exception) {
            log.warn("could not follow pointer capture; a game's view cannot turn with the mouse", e)
            false
        }
        if (!listening) log.info("the framework does not report pointer capture; it stays with Android")
    }

    /** The framework says the window [token] gained or lost capture. Called on the agent's thread. */
    fun changed(token: Any, captured: Boolean, uid: Int) {
        if (captured) {
            val taskId = taskOf(uid)
            if (taskId == null) {
                log.info("a window of uid $uid took pointer capture in no task the host shows")
                return
            }
            val before = synchronized(lock) {
                val before = held
                if (before != null && before.token == token && before.taskId == taskId) return
                held = Held(token, taskId, uid)
                generation++
                before
            }
            if (before != null && before.taskId != taskId) tell(before.taskId, false)
            log.info("task $taskId took pointer capture")
            tell(taskId, true)
        } else {
            val lost = synchronized(lock) {
                val lost = held?.takeIf { it.token == token } ?: return
                held = null
                generation++
                lost
            }
            log.info("task ${lost.taskId} let pointer capture go")
            tell(lost.taskId, false)
        }
    }

    /**
     * The task of the window that took capture, whose app runs as [uid]: the focused task, or,
     * when that is another app's or there is none, the one task of the app the host was told
     * about; null when there is no such one task.
     */
    private fun taskOf(uid: Int): Int? {
        val focused = focusedTask()
        val uidOf = { taskId: Int -> packageOf(taskId)?.let(windows::uidOf) }
        if (focused != null && uidOf(focused).let { it == null || it == uid }) return focused
        // Never another app's task: a capture no one task can be named for locks no window.
        return tasks().filter { uidOf(it) == uid }.singleOrNull()
    }

    /**
     * The host let the capture of [taskId] go. The window's capture is ended; the framework then
     * says so ([changed]). Called on the agent's thread.
     */
    fun hostReleased(taskId: Int) {
        val window = synchronized(lock) { held?.takeIf { it.taskId == taskId } } ?: return
        val asked = try {
            windows.release(window.token)
        } catch (e: Exception) {
            log.warn("could not end the pointer capture of task $taskId", e)
            false
        }
        if (asked) return
        // The framework will not say the capture ended, so the host is told here that the task
        // holds none, and a later capture starts afresh.
        synchronized(lock) {
            if (held === window) {
                held = null
                generation++
            }
        }
        tell(taskId, false)
    }

    /** Tells the host again which task holds capture, after it connected again. */
    fun resend() {
        val taskId = captureTask() ?: return
        tell(taskId, true)
    }

    /** Moves the guest's mouse as the host's captured mouse moved. Called on the input thread. */
    fun handle(event: CapturedPointer) {
        val generationNow = synchronized(lock) {
            if (held?.taskId != event.taskId) return
            generation
        }
        if (generationNow != seenGeneration) {
            seenGeneration = generationNow
            navigation = 0
        }
        val taskId = event.taskId
        val last = navigation
        val current = event.buttons and NAVIGATION_BUTTONS
        navigation = current
        navigationKeys(taskId, current and last.inv(), down = true)
        mouse.captured(event.dx, event.dy, event.buttons, vscroll = event.scrollY, hscroll = event.scrollX)
        navigationKeys(taskId, last and current.inv(), down = false)
    }

    /** The Back and Forward keys of the back and forward buttons among [changedButtons]. */
    private fun navigationKeys(taskId: Int, changedButtons: Int, down: Boolean) {
        if (changedButtons and MotionEvent.BUTTON_BACK != 0) onNavigationKey(taskId, KeyEvent.KEYCODE_BACK, down)
        if (changedButtons and MotionEvent.BUTTON_FORWARD != 0) onNavigationKey(taskId, KeyEvent.KEYCODE_FORWARD, down)
    }

    private fun tell(taskId: Int, captured: Boolean) {
        send(
            Envelope.newBuilder()
                .setPointerCapture(
                    io.github.thisisthepy.dsa.control.v1.PointerCapture.newBuilder()
                        .setTaskId(taskId)
                        .setCaptured(captured),
                )
                .build()
                .toByteArray(),
        )
    }

    private companion object {
        /** The buttons that are keys, not the mouse's own. */
        const val NAVIGATION_BUTTONS = MotionEvent.BUTTON_BACK or MotionEvent.BUTTON_FORWARD
    }
}
