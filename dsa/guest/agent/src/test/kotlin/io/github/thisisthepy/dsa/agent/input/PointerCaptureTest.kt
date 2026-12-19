package io.github.thisisthepy.dsa.agent.input

import android.view.KeyEvent
import android.view.MotionEvent
import io.github.thisisthepy.dsa.agent.FakeMouseChannel
import io.github.thisisthepy.dsa.agent.RecordingLog
import io.github.thisisthepy.dsa.control.v1.CapturedPointer
import io.github.thisisthepy.dsa.control.v1.Envelope
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PointerCaptureTest {
    /** The framework's side: what the agent asked it to end, and whether it takes the request. */
    private class FakeWindows : PointerCaptureWindows {
        var listener: CaptureListener? = null
        val released = mutableListOf<Any>()
        var refuse = false
        val uids = mutableMapOf("com.example.game" to 10123, "com.example.notes" to 10200)

        override fun uidOf(packageName: String): Int? = uids[packageName]

        override fun watch(listener: CaptureListener): Boolean {
            this.listener = listener
            return true
        }

        override fun release(token: Any): Boolean {
            if (refuse) return false
            released += token
            return true
        }
    }

    private val daemon = FakeMouseChannel()
    private val windows = FakeWindows()
    private val log = RecordingLog()
    private val mouse = GuestMouse(daemon, { 300f to 200f }, { 1200 to 800 }, log)
    private var focused: Int? = 7
    private val packages = mutableMapOf(7 to "com.example.game", 8 to "com.example.notes")
    private val sent = mutableListOf<Pair<Int, Boolean>>()
    private val navigation = mutableListOf<Triple<Int, Int, Boolean>>()
    private val capture = PointerCapture(
        mouse,
        windows,
        focusedTask = { focused },
        tasks = { packages.keys },
        packageOf = { packages[it] },
        send = { frame ->
            val envelope = Envelope.parseFrom(frame)
            assertEquals(Envelope.BodyCase.POINTER_CAPTURE, envelope.bodyCase)
            sent += envelope.pointerCapture.taskId to envelope.pointerCapture.captured
        },
        log = log,
    ) { taskId, keyCode, down -> navigation += Triple(taskId, keyCode, down) }

    /** The game's window in task 7. */
    private val game = Any()

    private fun captured(
        dx: Float = 0f,
        dy: Float = 0f,
        buttons: Int = 0,
        scrollX: Float = 0f,
        scrollY: Float = 0f,
        taskId: Int = 7,
    ): CapturedPointer = CapturedPointer.newBuilder()
        .setTaskId(taskId)
        .setDx(dx)
        .setDy(dy)
        .setButtons(buttons)
        .setScrollX(scrollX)
        .setScrollY(scrollY)
        .build()

    /** What the guest's mouse was given: kind, x, y, buttons, wheel, hwheel. */
    private fun given(): List<List<Number>> =
        daemon.calls.map { listOf(it.kind, it.x, it.y, it.buttons, it.wheel, it.hwheel) }

    @Test
    fun fr5_a_capture_the_framework_grants_is_told_to_the_host_with_its_task() {
        capture.start { work -> work() }
        windows.listener!!.changed(game, true, 10123)
        assertEquals(listOf(7 to true), sent)
        assertEquals(7, capture.captureTask())
        // A change between the captured modes is not news.
        capture.changed(game, true, 10123)
        assertEquals(listOf(7 to true), sent)
    }

    @Test
    fun fr5_captured_motion_reaches_the_guests_mouse_as_relative_motion() {
        capture.changed(game, true, 10123)
        capture.handle(captured(dx = 3f, dy = -2f))
        assertEquals(listOf(listOf(MouseChannel.CAPTURED, 3f, -2f, 0, 0, 0)), given())
    }

    @Test
    fun fr5_captured_buttons_and_wheels_go_to_the_guests_mouse_as_the_host_holds_them() {
        capture.changed(game, true, 10123)
        val both = MotionEvent.BUTTON_PRIMARY or MotionEvent.BUTTON_SECONDARY
        capture.handle(captured(dx = 1f, buttons = MotionEvent.BUTTON_PRIMARY))
        capture.handle(captured(buttons = both))
        capture.handle(captured(dx = 2f, buttons = both))
        capture.handle(captured(buttons = MotionEvent.BUTTON_SECONDARY))
        capture.handle(captured(buttons = 0, scrollY = 0.5f, scrollX = -1f))
        assertEquals(
            listOf(
                listOf(MouseChannel.CAPTURED, 1f, 0f, MotionEvent.BUTTON_PRIMARY, 0, 0),
                listOf(MouseChannel.CAPTURED, 0f, 0f, both, 0, 0),
                listOf(MouseChannel.CAPTURED, 2f, 0f, both, 0, 0),
                listOf(MouseChannel.CAPTURED, 0f, 0f, MotionEvent.BUTTON_SECONDARY, 0, 0),
                // The wheels in 120ths of a notch.
                listOf(MouseChannel.CAPTURED, 0f, 0f, 0, 60, -120),
            ),
            given(),
        )
    }

    @Test
    fun fr5_a_captured_back_button_is_the_back_key_and_presses_nothing() {
        capture.changed(game, true, 10123)
        capture.handle(captured(buttons = MotionEvent.BUTTON_BACK))
        capture.handle(captured(buttons = 0))
        assertEquals(
            listOf(Triple(7, KeyEvent.KEYCODE_BACK, true), Triple(7, KeyEvent.KEYCODE_BACK, false)),
            navigation,
        )
        assertTrue(daemon.calls.all { it.buttons == 0 })
    }

    @Test
    fun fr5_captured_motion_for_a_task_without_capture_is_dropped() {
        capture.handle(captured(dx = 5f))
        capture.changed(game, true, 10123)
        capture.handle(captured(dx = 5f, taskId = 8))
        assertTrue(daemon.calls.isEmpty())
    }

    @Test
    fun fr5_pointer_capture_ends_when_the_app_lets_go() {
        capture.changed(game, true, 10123)
        capture.handle(captured(buttons = MotionEvent.BUTTON_PRIMARY))
        // Another window's word changes nothing.
        capture.changed(Any(), false, 10123)
        assertEquals(listOf(7 to true), sent)
        capture.changed(game, false, 10123)
        assertEquals(listOf(7 to true, 7 to false), sent)
        assertNull(capture.captureTask())
        daemon.calls.clear()
        capture.handle(captured(dx = 1f))
        assertTrue(daemon.calls.isEmpty())
        // The mouse moves to a place again from where the framework says its pointer is: the
        // daemon forgot the place under capture.
        mouse.moveTo(10f, 10f, 0)
        assertEquals(listOf(MouseChannel.PLACE, MouseChannel.MOVE_TO), daemon.calls.map { it.kind })
    }

    @Test
    fun fr5_a_capture_the_host_lets_go_is_ended_in_the_framework() {
        capture.changed(game, true, 10123)
        capture.hostReleased(8)
        assertTrue(windows.released.isEmpty())
        capture.hostReleased(7)
        assertEquals(listOf(game), windows.released)
        // The framework then says the window lost it, and the host hears so once.
        capture.changed(game, false, 10123)
        assertEquals(listOf(7 to true, 7 to false), sent)
    }

    @Test
    fun fr5_a_release_the_framework_cannot_take_still_frees_the_host() {
        capture.changed(game, true, 10123)
        windows.refuse = true
        capture.hostReleased(7)
        assertEquals(listOf(7 to true, 7 to false), sent)
        assertNull(capture.captureTask())
    }

    @Test
    fun fr5_a_capture_is_the_asking_apps_task_while_the_focus_has_not_caught_up() {
        // The agent still takes Notes (task 8) as focused, but the game (uid 10123) asked.
        focused = 8
        capture.changed(game, true, 10123)
        assertEquals(listOf(7 to true), sent)
    }

    @Test
    fun fr5_a_capture_in_no_task_is_not_told_to_the_host() {
        // No task has the focus, and the app that asked (uid 10999) has none the host shows.
        focused = null
        capture.changed(game, true, 10999)
        assertTrue(sent.isEmpty())
        assertNull(capture.captureTask())
    }

    @Test
    fun fr5_a_host_that_connects_again_hears_which_task_holds_capture() {
        capture.resend()
        assertTrue(sent.isEmpty())
        capture.changed(game, true, 10123)
        capture.resend()
        assertEquals(listOf(7 to true, 7 to true), sent)
    }
}
