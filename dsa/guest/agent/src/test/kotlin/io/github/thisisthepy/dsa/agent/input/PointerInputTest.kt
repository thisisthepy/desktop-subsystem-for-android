package io.github.thisisthepy.dsa.agent.input

import android.view.InputDevice
import android.view.MotionEvent
import io.github.thisisthepy.dsa.agent.FakeInjector
import io.github.thisisthepy.dsa.agent.FakeMouseChannel
import io.github.thisisthepy.dsa.agent.RecordingLog
import io.github.thisisthepy.dsa.agent.tasks.TaskBounds
import io.github.thisisthepy.dsa.control.v1.PointerAction
import io.github.thisisthepy.dsa.control.v1.PointerEvent
import io.github.thisisthepy.dsa.control.v1.PointerTool
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class PointerInputTest {
    private val injector = FakeInjector()
    private val log = RecordingLog()
    private val bounds = mutableMapOf(7 to TaskBounds(100, 50, 500, 650), 8 to TaskBounds(600, 50, 1000, 650))
    private val navigation = mutableListOf<Triple<Int, Int, Boolean>>()
    private val daemon = FakeMouseChannel()

    /** Where the framework says its pointer is. */
    private var cursor: Pair<Float, Float>? = 300f to 200f
    private val mouse = GuestMouse(daemon, { cursor }, { 1200 to 800 }, log)
    private val input = PointerInput(injector, { bounds[it] }, log, mouse) { taskId, keyCode, down ->
        navigation += Triple(taskId, keyCode, down)
    }

    private fun event(
        action: PointerAction,
        x: Float,
        y: Float,
        tool: PointerTool = PointerTool.POINTER_TOOL_MOUSE,
        buttons: Int = 0,
        pointerId: Int = 0,
        pressure: Float = if (buttons != 0) 1f else 0f,
        taskId: Int = 7,
    ): PointerEvent = PointerEvent.newBuilder()
        .setTaskId(taskId)
        .setAction(action)
        .setTool(tool)
        .setPointerId(pointerId)
        .setX(x)
        .setY(y)
        .setButtons(buttons)
        .setPressure(pressure)
        .build()

    private fun actions() = injector.injected.map { it.action }

    @Test
    fun fr5_the_mouse_back_and_forward_buttons_are_keys_that_press_nothing() {
        val back = MotionEvent.BUTTON_BACK
        val forward = MotionEvent.BUTTON_FORWARD
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 10f, 10f, buttons = back))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 10f, 10f, buttons = 0))
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 10f, 10f, buttons = forward, taskId = 8))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 10f, 10f, buttons = 0, taskId = 8))

        assertEquals(
            listOf(
                Triple(7, android.view.KeyEvent.KEYCODE_BACK, true),
                Triple(7, android.view.KeyEvent.KEYCODE_BACK, false),
                Triple(8, android.view.KeyEvent.KEYCODE_FORWARD, true),
                Triple(8, android.view.KeyEvent.KEYCODE_FORWARD, false),
            ),
            navigation,
        )
        // Nothing under the pointer was pressed.
        assertTrue(daemon.calls.all { it.buttons == 0 })
    }

    @Test
    fun fr5_back_while_the_primary_button_is_held_keeps_the_press_and_adds_the_key() {
        val primary = MotionEvent.BUTTON_PRIMARY
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 10f, 10f, buttons = primary))
        input.handle(event(PointerAction.POINTER_ACTION_MOVE, 12f, 10f, buttons = primary or MotionEvent.BUTTON_BACK))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 12f, 10f, buttons = 0))

        assertEquals(
            listOf(Triple(7, android.view.KeyEvent.KEYCODE_BACK, true), Triple(7, android.view.KeyEvent.KEYCODE_BACK, false)),
            navigation,
        )
        assertEquals(listOf(primary, primary, 0), daemon.moves().map { it.third })
    }

    @Test
    fun fr5_the_mouse_moves_the_guests_own_pointer_and_injects_nothing() {
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f))
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 6f, 5f, buttons = MotionEvent.BUTTON_PRIMARY))
        input.handle(event(PointerAction.POINTER_ACTION_MOVE, 9f, 7f, buttons = MotionEvent.BUTTON_PRIMARY))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 9f, 7f))

        assertTrue(injector.injected.isEmpty())
        // The daemon did not know the place: the framework's was given first, once.
        assertEquals(MouseChannel.PLACE, daemon.calls.first().kind)
        assertEquals(300f to 200f, daemon.calls.first().let { it.x to it.y })
        assertEquals(1, daemon.calls.count { it.kind == MouseChannel.PLACE })
        // Each event goes to its place on the display, the task's place added.
        assertEquals(
            listOf(
                Triple(105f, 55f, 0),
                Triple(106f, 55f, MotionEvent.BUTTON_PRIMARY),
                Triple(109f, 57f, MotionEvent.BUTTON_PRIMARY),
                Triple(109f, 57f, 0),
            ),
            daemon.moves(),
        )
        // Relative to where the framework's pointer was.
        assertEquals(listOf(-195 to -145, 1 to 0, 3 to 2), daemon.motion)
    }

    @Test
    fun fr5_the_four_corners_of_a_task_land_on_its_corners_on_the_display() {
        for ((x, y) in listOf(0f to 0f, 399f to 0f, 0f to 599f, 399f to 599f)) {
            input.handle(event(PointerAction.POINTER_ACTION_DOWN, x, y, buttons = MotionEvent.BUTTON_PRIMARY))
            input.handle(event(PointerAction.POINTER_ACTION_UP, x, y))
        }
        val downs = daemon.moves().filter { it.third != 0 }
        assertEquals(
            listOf(100f to 50f, 499f to 50f, 100f to 649f, 499f to 649f),
            downs.map { it.first to it.second },
        )
    }

    @Test
    fun fr5_buttons_go_down_and_up_as_the_host_holds_them() {
        val both = MotionEvent.BUTTON_PRIMARY or MotionEvent.BUTTON_SECONDARY
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 10f, 10f, buttons = MotionEvent.BUTTON_PRIMARY))
        input.handle(event(PointerAction.POINTER_ACTION_MOVE, 10f, 10f, buttons = both))
        input.handle(event(PointerAction.POINTER_ACTION_MOVE, 10f, 10f, buttons = MotionEvent.BUTTON_SECONDARY))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 10f, 10f))
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 10f, 10f, buttons = MotionEvent.BUTTON_TERTIARY))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 10f, 10f))

        assertEquals(
            listOf(MotionEvent.BUTTON_PRIMARY, both, MotionEvent.BUTTON_SECONDARY, 0, MotionEvent.BUTTON_TERTIARY, 0),
            daemon.moves().map { it.third },
        )
    }

    @Test
    fun fr5_the_wheel_turns_in_120ths_of_a_notch_at_the_mouses_place() {
        fun wheel(scrollY: Float, scrollX: Float = 0f) =
            PointerEvent.newBuilder(event(PointerAction.POINTER_ACTION_SCROLL, 20f, 30f))
                .setScrollY(scrollY)
                .setScrollX(scrollX)
                .build()
        input.handle(wheel(1f))
        input.handle(wheel(-1f))
        // A high resolution wheel or a precise touchpad: half a notch, then a quarter.
        input.handle(wheel(0.5f))
        input.handle(wheel(0f, scrollX = 0.25f))

        val scrolls = daemon.calls.filter { it.kind == MouseChannel.MOVE_TO }
        assertEquals(listOf(120, -120, 60, 0), scrolls.map { it.wheel })
        assertEquals(listOf(0, 0, 0, 30), scrolls.map { it.hwheel })
        assertTrue(scrolls.all { it.x == 120f && it.y == 80f })
        assertTrue(injector.injected.isEmpty())
    }

    @Test
    fun fr5_a_cancelled_mouse_gesture_releases_its_buttons() {
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 10f, 10f, buttons = MotionEvent.BUTTON_PRIMARY))
        input.handle(event(PointerAction.POINTER_ACTION_CANCEL, 10f, 10f, buttons = MotionEvent.BUTTON_PRIMARY))

        assertEquals(listOf(MotionEvent.BUTTON_PRIMARY, 0), daemon.moves().map { it.third })
        assertEquals(0, daemon.buttons)
    }

    @Test
    fun fr5_leaving_the_window_parks_the_pointer_where_no_window_is() {
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f, taskId = 7))
        // The host's HOVER_EXIT for the first window comes after the second window's first move:
        // it parks nothing.
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 20f, 30f, taskId = 8))
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_EXIT, 6f, 5f, taskId = 7))
        assertEquals(620f to 80f, daemon.moves().last().let { it.first to it.second })

        // Leaving the second window parks the pointer at the display's bottom right pixel, in
        // the strip no task may cover.
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_EXIT, 20f, 30f, taskId = 8))
        assertEquals(Triple(1199f, 799f, 0), daemon.moves().last())
    }

    @Test
    fun fr5_a_drag_out_of_the_window_keeps_its_button() {
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 5f, 5f, buttons = MotionEvent.BUTTON_PRIMARY))
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_EXIT, 5f, 5f))
        assertEquals(MotionEvent.BUTTON_PRIMARY, daemon.buttons)
        // Beyond the display, the pointer stops at its edge.
        input.handle(event(PointerAction.POINTER_ACTION_MOVE, -500f, 5f, buttons = MotionEvent.BUTTON_PRIMARY))
        assertEquals(Triple(0f, 55f, MotionEvent.BUTTON_PRIMARY), daemon.moves().last())
    }

    @Test
    fun fr5_the_pointers_place_is_read_again_when_the_daemon_forgets_it() {
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f))
        // The daemon started again, or a capture ended: it does not know where the pointer is.
        daemon.place = null
        cursor = 50f to 60f
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 6f, 5f))

        assertEquals(2, daemon.calls.count { it.kind == MouseChannel.PLACE })
        assertEquals(50f to 60f, daemon.calls.last { it.kind == MouseChannel.PLACE }.let { it.x to it.y })
        assertEquals(106 to 55, daemon.place)

        // A framework that has no pointer yet: it goes to the top left corner, where it stops.
        daemon.place = null
        cursor = null
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 7f, 5f))
        assertEquals(107 to 55, daemon.place)
        assertTrue(daemon.calls.any { it.kind == MouseChannel.CAPTURED && it.x < -10_000f })
    }

    @Test
    fun fr5_a_display_change_gives_the_daemon_the_pointers_place_again() {
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f))
        cursor = 400f to 300f
        mouse.displayChanged()
        assertEquals(400 to 300, daemon.place)
    }

    @Test
    fun fr5_a_mouse_the_daemon_refuses_is_said_once() {
        daemon.connected = false
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f))
        assertTrue(daemon.calls.isEmpty())
        val refusing = GuestMouse({ _, _, _, _, _, _ -> throw IllegalArgumentException("no mouse") }, { cursor }, { 1200 to 800 }, log)
        refusing.moveTo(1f, 1f, 0)
        refusing.moveTo(2f, 1f, 0)
        assertEquals(1, log.lines.count { "refused the host's mouse" in it })
    }

    private fun touch(action: PointerAction, pointerId: Int, x: Float, y: Float) =
        event(action, x, y, tool = PointerTool.POINTER_TOOL_TOUCH, pointerId = pointerId, pressure = 1f)

    @Test
    fun fr5_every_finger_down_goes_in_each_event_of_a_touch() {
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 11, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 12, 200f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_MOVE, 12, 210f, 20f))
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 11, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 12, 210f, 20f))

        assertEquals(
            listOf(
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_POINTER_DOWN or (1 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT),
                MotionEvent.ACTION_MOVE,
                MotionEvent.ACTION_POINTER_UP or (0 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT),
                MotionEvent.ACTION_UP,
            ),
            actions(),
        )
        assertEquals(listOf(1, 2, 2, 2, 1), injector.injected.map { it.pointers.size })
        val move = injector.injected[2]
        assertEquals(listOf(0, 1), move.pointers.map { it.id })
        assertEquals(310f to 70f, move.pointers[1].let { it.x to it.y })
        assertTrue(injector.injected.all { it.source == InputDevice.SOURCE_TOUCHSCREEN })
        assertTrue(injector.injected.all { event -> event.pointers.all { it.toolType == MotionEvent.TOOL_TYPE_FINGER } })
        assertEquals(listOf(1), injector.injected.last().pointers.map { it.id })
    }

    @Test
    fun fr5_ten_fingers_with_any_host_ids_get_the_pointer_ids_0_to_9() {
        // Windows numbers its contacts with large IDs; the input dispatcher takes 0 to 31.
        val hostIds = (0 until 10).map { 1500 + it * 7 }
        for ((finger, id) in hostIds.withIndex()) {
            input.handle(touch(PointerAction.POINTER_ACTION_DOWN, id, 20f + finger * 30f, 300f))
        }
        val last = injector.injected.last()
        assertEquals((0 until 10).toList(), last.pointers.map { it.id })
        assertEquals(
            listOf(MotionEvent.ACTION_DOWN) +
                (1 until 10).map { MotionEvent.ACTION_POINTER_DOWN or (it shl MotionEvent.ACTION_POINTER_INDEX_SHIFT) },
            actions(),
        )
        assertTrue(injector.injected.all { event -> event.pointers.all { it.id in 0..31 } })
        assertEquals((0 until 10).map { 120f + it * 30f to 350f }, last.pointers.map { it.x to it.y })
    }

    @Test
    fun fr5_a_lifted_fingers_pointer_id_goes_to_the_next_finger_in_order() {
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 900, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 901, 20f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 902, 30f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 900, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 903, 40f, 10f))

        val (lift, down) = injector.injected.takeLast(2)
        assertEquals(MotionEvent.ACTION_POINTER_UP or (0 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT), lift.action)
        // The new finger takes ID 0 again, and comes first, as a touchscreen lists its pointers.
        assertEquals(MotionEvent.ACTION_POINTER_DOWN or (0 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT), down.action)
        assertEquals(listOf(0, 1, 2), down.pointers.map { it.id })
        assertEquals(listOf(140f, 120f, 130f), down.pointers.map { it.x })
    }

    @Test
    fun fr5_a_pinch_moves_both_fingers_in_each_event() {
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 40, 180f, 300f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 41, 220f, 300f))
        for (step in 1..3) {
            input.handle(touch(PointerAction.POINTER_ACTION_MOVE, 40, 180f - step * 20f, 300f))
            input.handle(touch(PointerAction.POINTER_ACTION_MOVE, 41, 220f + step * 20f, 300f))
        }
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 40, 120f, 300f))
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 41, 280f, 300f))

        val moves = injector.injected.filter { it.action == MotionEvent.ACTION_MOVE }
        assertEquals(6, moves.size)
        assertTrue(moves.all { it.pointers.size == 2 })
        assertEquals(listOf(220f, 380f), moves.last().pointers.map { it.x })
        assertEquals(MotionEvent.ACTION_UP, injector.injected.last().action)
        assertTrue(injector.injected.all { it.downTime == injector.injected.first().downTime })
    }

    @Test
    fun fr5_a_finger_drag_and_fling_are_touch_moves_never_a_scroll() {
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 5, 200f, 500f))
        for (step in 1..5) {
            injector.clock += 8
            input.handle(touch(PointerAction.POINTER_ACTION_MOVE, 5, 200f, 500f - step * 80f))
        }
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 5, 200f, 100f))
        // A scroll from a finger is not something a touchscreen does.
        input.handle(touch(PointerAction.POINTER_ACTION_SCROLL, 5, 200f, 100f))

        assertEquals(
            listOf(MotionEvent.ACTION_DOWN) + List(5) { MotionEvent.ACTION_MOVE } + MotionEvent.ACTION_UP,
            actions(),
        )
        assertTrue(injector.injected.all { it.source == InputDevice.SOURCE_TOUCHSCREEN })
        assertEquals(1000L, injector.injected.last().downTime)
    }

    @Test
    fun fr5_a_held_finger_is_a_down_until_it_lifts_so_the_guest_sees_a_long_press() {
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 5, 200f, 200f))
        injector.clock += 800
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 5, 200f, 200f))

        assertEquals(listOf(MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP), actions())
        assertEquals(1000L, injector.injected.last().downTime)
        assertEquals(0, injector.injected.first().buttonState)
    }

    @Test
    fun fr5_fingers_on_two_task_windows_are_one_touch_of_the_display() {
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 60, 10f, 10f).toBuilder().setTaskId(7).build())
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 61, 10f, 10f).toBuilder().setTaskId(8).build())
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 61, 10f, 10f).toBuilder().setTaskId(8).build())
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 60, 10f, 10f).toBuilder().setTaskId(7).build())

        assertEquals(
            listOf(
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_POINTER_DOWN or (1 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT),
                MotionEvent.ACTION_POINTER_UP or (1 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT),
                MotionEvent.ACTION_UP,
            ),
            actions(),
        )
        assertEquals(listOf(110f to 60f, 610f to 60f), injector.injected[1].pointers.map { it.x to it.y })
    }

    @Test
    fun fr5_a_touch_carries_at_most_16_fingers() {
        for (finger in 0 until 17) input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 100 + finger, finger * 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_MOVE, 116, 5f, 5f))

        assertEquals(16, injector.injected.size)
        assertEquals(16, injector.injected.last().pointers.size)
    }

    @Test
    fun fr5_a_task_that_ends_under_a_finger_cancels_the_touch() {
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 1, 10f, 10f))
        input.retainTasks(setOf(8))
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 1, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 2, 10f, 10f).toBuilder().setTaskId(8).build())

        assertEquals(listOf(MotionEvent.ACTION_DOWN, MotionEvent.ACTION_CANCEL, MotionEvent.ACTION_DOWN), actions())
    }

    @Test
    fun fr5_a_finger_that_was_never_down_moves_nothing() {
        input.handle(touch(PointerAction.POINTER_ACTION_MOVE, 3, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 3, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_CANCEL, 3, 10f, 10f))

        assertTrue(injector.injected.isEmpty())
    }

    @Test
    fun fr5_a_cancelled_touch_cancels_every_finger() {
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 1, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 2, 20f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_CANCEL, 1, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_MOVE, 2, 20f, 30f))

        assertEquals(MotionEvent.ACTION_CANCEL, injector.injected.last().action)
        assertEquals(2, injector.injected.last().pointers.size)
        assertEquals(3, injector.injected.size)
    }

    @Test
    fun fr5_a_pen_is_a_stylus_with_its_pressure_buttons_and_hover() {
        val pen = PointerTool.POINTER_TOOL_PEN
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f, tool = pen, buttons = MotionEvent.BUTTON_STYLUS_PRIMARY))
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 5f, 5f, tool = pen, pressure = 0.25f))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 5f, 5f, tool = pen, pressure = 0.25f))
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 5f, 5f, tool = PointerTool.POINTER_TOOL_ERASER, pressure = 0.5f))

        assertEquals(
            listOf(
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
                MotionEvent.ACTION_HOVER_EXIT,
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_UP,
                MotionEvent.ACTION_DOWN,
            ),
            actions(),
        )
        assertTrue(injector.injected.all { it.source == InputDevice.SOURCE_STYLUS })
        assertEquals(MotionEvent.BUTTON_STYLUS_PRIMARY, injector.injected[1].buttonState)
        assertEquals(0.25f, injector.injected[3].pointers.single().pressure)
        assertEquals(MotionEvent.TOOL_TYPE_STYLUS, injector.injected[3].pointers.single().toolType)
        assertEquals(MotionEvent.TOOL_TYPE_ERASER, injector.injected[5].pointers.single().toolType)
    }

    @Test
    fun fr5_a_windows_touch_is_a_finger_on_the_touchscreen_and_a_pen_a_stylus() {
        // What the Windows host sends for a touch screen's finger and a pen (the touch and the
        // pen tools on the control channel) reaches the app as a touchscreen's finger and as a
        // stylus, never as the mouse.
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 41, 40f, 60f))
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 41, 40f, 60f))
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 60f, 80f, tool = PointerTool.POINTER_TOOL_PEN, pointerId = 42, pressure = 0.5f))

        val (fingerDown, fingerUp, penDown) = injector.injected
        assertEquals(MotionEvent.ACTION_DOWN, fingerDown.action)
        assertEquals(MotionEvent.ACTION_UP, fingerUp.action)
        for (finger in listOf(fingerDown, fingerUp)) {
            assertEquals(InputDevice.SOURCE_TOUCHSCREEN, finger.source)
            assertEquals(MotionEvent.TOOL_TYPE_FINGER, finger.pointers.single().toolType)
        }
        assertEquals(140f to 110f, fingerDown.pointers.single().let { it.x to it.y })
        assertEquals(MotionEvent.ACTION_DOWN, penDown.action)
        assertEquals(InputDevice.SOURCE_STYLUS, penDown.source)
        assertEquals(MotionEvent.TOOL_TYPE_STYLUS, penDown.pointers.single().toolType)
        assertEquals(0.5f, penDown.pointers.single().pressure)
    }

    @Test
    fun fr5_a_pens_tilt_is_the_angle_from_upright_and_the_direction_it_leans() {
        val pen = PointerTool.POINTER_TOOL_PEN
        fun tilted(x: Float, y: Float) = event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f, tool = pen)
            .toBuilder().setTiltX(x).setTiltY(y).build()
        input.handle(tilted(0f, 0f))
        input.handle(tilted(30f, 0f))
        input.handle(tilted(0f, 45f))
        input.handle(tilted(0f, -45f))

        val pointers = injector.injected.drop(1).map { it.pointers.single() }
        assertEquals(0f, pointers[0].tilt)
        // Its top leaning right: 30 degrees from upright, its tip pointing left.
        assertEquals(Math.toRadians(30.0).toFloat(), pointers[1].tilt, 1e-5f)
        assertEquals((-Math.PI / 2).toFloat(), pointers[1].orientation, 1e-5f)
        // Leaning toward the user, and away from the user.
        assertEquals(Math.toRadians(45.0).toFloat(), pointers[2].tilt, 1e-5f)
        assertEquals(0f, pointers[2].orientation, 1e-5f)
        assertEquals(Math.PI.toFloat(), kotlin.math.abs(pointers[3].orientation), 1e-5f)
    }

    @Test
    fun fr5_a_finger_has_no_tilt() {
        input.handle(
            touch(PointerAction.POINTER_ACTION_DOWN, 1, 10f, 10f).toBuilder().setTiltX(40f).setTiltY(10f).build(),
        )

        assertEquals(0f, injector.injected.single().pointers.single().tilt)
    }

    private fun assertNothingRefused() = assertEquals(emptyList<String>(), injector.rejected.map { it.second })

    @Test
    fun fr5_a_press_in_another_window_takes_the_buttons_as_the_host_holds_them() {
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 1f, 1f, buttons = MotionEvent.BUTTON_PRIMARY, taskId = 7))
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 1f, 1f, buttons = MotionEvent.BUTTON_PRIMARY, taskId = 8))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 1f, 1f, taskId = 8))

        assertEquals(
            listOf(
                Triple(101f, 51f, MotionEvent.BUTTON_PRIMARY),
                Triple(601f, 51f, MotionEvent.BUTTON_PRIMARY),
                Triple(601f, 51f, 0),
            ),
            daemon.moves(),
        )
    }

    @Test
    fun fr5_moving_the_pen_into_another_window_ends_its_hover_in_the_first() {
        val pen = PointerTool.POINTER_TOOL_PEN
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f, tool = pen, taskId = 7))
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 20f, 30f, tool = pen, taskId = 8))
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_EXIT, 6f, 5f, tool = pen, taskId = 7))
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 20f, 30f, tool = pen, pressure = 0.5f, taskId = 8))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 20f, 30f, tool = pen, pressure = 0.5f, taskId = 8))
        // A finger is the same stream as the pen to the framework, which takes no touch while
        // anything hovers: the pen's hover ends, and the finger's touch lands.
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 20f, 30f, tool = pen, taskId = 8))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 1, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 1, 10f, 10f))

        assertNothingRefused()
        assertEquals(
            listOf(
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
                MotionEvent.ACTION_HOVER_EXIT,
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
                MotionEvent.ACTION_HOVER_EXIT,
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_UP,
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
                MotionEvent.ACTION_HOVER_EXIT,
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_UP,
            ),
            actions(),
        )
        assertEquals(105f to 55f, injector.injected[2].pointers.single().let { it.x to it.y })
        assertEquals(InputDevice.SOURCE_TOUCHSCREEN, injector.injected.last().source)
    }

    @Test
    fun fr5_input_for_a_task_the_host_was_not_told_about_is_dropped_and_said_once() {
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 1f, 1f, taskId = 99))
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 2f, 1f, taskId = 99))

        assertTrue(injector.injected.isEmpty())
        assertEquals(1, log.lines.count { "task 99" in it })
    }

    @Test
    fun nfr5_a_refused_injection_is_said_once_and_the_next_one_still_goes() {
        // The pen, since the mouse is the guest's own mouse and is never injected.
        val pen = PointerTool.POINTER_TOOL_PEN
        injector.refuse = true
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 1f, 1f, tool = pen))
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 2f, 1f, tool = pen))
        assertEquals(1, log.lines.count { "refused" in it })

        injector.refuse = false
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 3f, 1f, tool = pen))
        // The framework never took the hover, so it begins again.
        assertEquals(listOf(MotionEvent.ACTION_HOVER_ENTER, MotionEvent.ACTION_HOVER_MOVE), actions())
    }

    @Test
    fun fr5_a_task_that_ends_releases_the_mouse_buttons_held_in_it() {
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 1f, 1f, buttons = MotionEvent.BUTTON_PRIMARY))
        input.retainTasks(setOf(8))

        assertEquals(Triple(101f, 51f, 0), daemon.moves().last())
        assertEquals(0, daemon.buttons)
        // A hover over a task that ended releases nothing more.
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 1f, 1f, taskId = 8))
        val calls = daemon.calls.size
        input.retainTasks(setOf(8))
        assertEquals(calls, daemon.calls.size)
    }

    /** The key map's touchscreen: what it was given, and whether it takes it. */
    private class FakeKeyMapTouchscreen : KeyMapTouchscreen {
        val given = mutableListOf<Pair<Int, Int>>()
        val at = mutableListOf<Pair<Float, Float>>()
        var takes = true

        override fun touch(pointerId: Int, action: Int, x: Float, y: Float): Boolean {
            if (!takes) return false
            given += pointerId to action
            at += x to y
            return true
        }
    }

    private val keyMapDevice = FakeKeyMapTouchscreen()
    private val mapped = PointerInput(injector, { bounds[it] }, log, mouse, keyMapDevice)

    private fun keyMapTouch(action: PointerAction, control: Int, x: Float, y: Float, taskId: Int = 7) =
        event(
            action,
            x,
            y,
            tool = PointerTool.POINTER_TOOL_TOUCH,
            pointerId = PointerInput.KEY_MAP_POINTERS + control,
            pressure = 1f,
            taskId = taskId,
        )

    @Test
    fun fr44_key_map_touches_go_to_their_own_device_and_the_mouse_still_moves() {
        // Three keys held down: the joystick, a hold and a repeat, as in the game.
        mapped.handle(keyMapTouch(PointerAction.POINTER_ACTION_DOWN, 0, 10f, 20f))
        mapped.handle(keyMapTouch(PointerAction.POINTER_ACTION_DOWN, 2, 30f, 40f))
        mapped.handle(keyMapTouch(PointerAction.POINTER_ACTION_DOWN, 1, 50f, 60f))
        mapped.handle(keyMapTouch(PointerAction.POINTER_ACTION_MOVE, 0, 15f, 20f))
        // The mouse moves and clicks while they are down.
        mapped.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f))
        mapped.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 6f, 5f))
        mapped.handle(event(PointerAction.POINTER_ACTION_DOWN, 6f, 5f, buttons = MotionEvent.BUTTON_PRIMARY))
        mapped.handle(event(PointerAction.POINTER_ACTION_UP, 6f, 5f))
        mapped.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 7f, 5f))

        assertNothingRefused()
        // Not one key map touch went through the framework's injection, and the mouse went to
        // the guest's mouse.
        assertTrue(injector.injected.isEmpty())
        assertEquals(
            listOf(0, 0, MotionEvent.BUTTON_PRIMARY, 0, 0),
            daemon.moves().map { it.third },
        )
        val first = PointerInput.KEY_MAP_POINTERS
        assertEquals(
            listOf(
                first to KeyMapTouchscreen.DOWN,
                first + 2 to KeyMapTouchscreen.DOWN,
                first + 1 to KeyMapTouchscreen.DOWN,
                first to KeyMapTouchscreen.MOVE,
            ),
            keyMapDevice.given,
        )
        // At the task's place on the display.
        assertEquals(110f to 70f, keyMapDevice.at.first())

        // Released: each lifts on its device, once.
        for (control in listOf(0, 1, 2)) {
            mapped.handle(keyMapTouch(PointerAction.POINTER_ACTION_UP, control, 1f, 1f))
            mapped.handle(keyMapTouch(PointerAction.POINTER_ACTION_UP, control, 1f, 1f))
        }
        assertEquals(3, keyMapDevice.given.count { it.second == KeyMapTouchscreen.UP })
    }

    /** The display's frames, which the test runs one at a time. */
    private class FakeFrames : FrameSource {
        private val waiting = mutableListOf<(Long) -> Unit>()
        var asked = 0

        override fun next(onFrame: (frameTimeNanos: Long) -> Unit) {
            asked++
            waiting += onFrame
        }

        /** Whether a frame is asked for and not run yet. */
        val wanted: Boolean get() = waiting.isNotEmpty()

        /** Runs the frame whose vsync was at [vsyncNanos] (just now, unless said). */
        fun frame(vsyncNanos: Long = System.nanoTime() + 1) {
            val due = waiting.toList()
            waiting.clear()
            due.forEach { it(vsyncNanos) }
        }
    }

    private val frames = FakeFrames()
    private val paced = PointerInput(injector, { bounds[it] }, log, mouse, keyMapDevice, frames)

    @Test
    fun fr44_a_tap_releases_after_the_app_has_the_press() {
        val first = PointerInput.KEY_MAP_POINTERS
        // The host sends the tap's press and lift together.
        paced.handle(keyMapTouch(PointerAction.POINTER_ACTION_DOWN, 0, 10f, 20f))
        paced.handle(keyMapTouch(PointerAction.POINTER_ACTION_UP, 0, 10f, 20f))
        assertEquals(listOf(first to KeyMapTouchscreen.DOWN), keyMapDevice.given)
        assertTrue("the press waits on the display's next frame", frames.wanted)

        // A frame whose vsync came before the press was written is not one the app had it in.
        frames.frame(vsyncNanos = 0L)
        assertEquals(listOf(first to KeyMapTouchscreen.DOWN), keyMapDevice.given)
        // The app takes the press in its next frame; the lift is not in that frame.
        frames.frame()
        assertEquals(listOf(first to KeyMapTouchscreen.DOWN), keyMapDevice.given)
        // The frame after it: the lift goes, at the tap's point.
        frames.frame()
        assertEquals(listOf(first to KeyMapTouchscreen.DOWN, first to KeyMapTouchscreen.UP), keyMapDevice.given)
        assertEquals(110f to 70f, keyMapDevice.at.last())

        // The next press waits for the app to have the lift in turn, then nothing is asked for.
        paced.handle(keyMapTouch(PointerAction.POINTER_ACTION_DOWN, 0, 10f, 20f))
        assertEquals(2, keyMapDevice.given.size)
        frames.frame()
        frames.frame()
        assertEquals(first to KeyMapTouchscreen.DOWN, keyMapDevice.given.last())
        paced.handle(keyMapTouch(PointerAction.POINTER_ACTION_UP, 0, 10f, 20f))
        frames.frame()
        frames.frame()
        assertEquals(first to KeyMapTouchscreen.UP, keyMapDevice.given.last())
        frames.frame()
        frames.frame()
        assertTrue("nothing waits, so no frame is asked for", !frames.wanted)
        assertTrue(injector.injected.isEmpty())
    }

    @Test
    fun fr44_a_joysticks_move_comes_after_the_app_has_the_press() {
        val first = PointerInput.KEY_MAP_POINTERS
        // The joystick lands on its centre and moves, in one call of the host's.
        paced.handle(keyMapTouch(PointerAction.POINTER_ACTION_DOWN, 0, 10f, 20f))
        paced.handle(keyMapTouch(PointerAction.POINTER_ACTION_MOVE, 0, 40f, 20f))
        assertEquals(listOf(first to KeyMapTouchscreen.DOWN), keyMapDevice.given)
        frames.frame()
        assertEquals(listOf(first to KeyMapTouchscreen.DOWN), keyMapDevice.given)
        frames.frame()
        assertEquals(listOf(first to KeyMapTouchscreen.DOWN, first to KeyMapTouchscreen.MOVE), keyMapDevice.given)
        assertEquals(140f to 70f, keyMapDevice.at.last())
        assertTrue("a move starts no wait", !frames.wanted)
        // Once the app has the press, the joystick's moves and its lift go at once.
        paced.handle(keyMapTouch(PointerAction.POINTER_ACTION_MOVE, 0, 10f, 50f))
        paced.handle(keyMapTouch(PointerAction.POINTER_ACTION_UP, 0, 10f, 50f))
        assertEquals(
            listOf(KeyMapTouchscreen.DOWN, KeyMapTouchscreen.MOVE, KeyMapTouchscreen.MOVE, KeyMapTouchscreen.UP),
            keyMapDevice.given.map { it.second },
        )
    }

    @Test
    fun fr44_a_waiting_contact_holds_up_no_other() {
        val first = PointerInput.KEY_MAP_POINTERS
        paced.handle(keyMapTouch(PointerAction.POINTER_ACTION_DOWN, 0, 10f, 20f))
        paced.handle(keyMapTouch(PointerAction.POINTER_ACTION_UP, 0, 10f, 20f))
        // A hold's press and the mouse go while the tap's lift waits.
        paced.handle(keyMapTouch(PointerAction.POINTER_ACTION_DOWN, 1, 30f, 40f))
        paced.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f))
        assertEquals(listOf(first to KeyMapTouchscreen.DOWN, first + 1 to KeyMapTouchscreen.DOWN), keyMapDevice.given)
        // The mouse went to the guest's mouse at its place on the display, and nothing was injected.
        assertEquals(listOf(Triple(105f, 55f, 0)), daemon.moves())
        assertTrue(injector.injected.isEmpty())
        // One frame is asked for both.
        assertEquals(1, frames.asked)
        frames.frame()
        frames.frame()
        assertEquals(first to KeyMapTouchscreen.UP, keyMapDevice.given.last())
    }

    @Test
    fun fr44_taps_faster_than_the_app_reads_are_kept_to_one_waiting_tap() {
        val first = PointerInput.KEY_MAP_POINTERS
        // A repeat taps ten times before the display shows a frame.
        repeat(10) {
            paced.handle(keyMapTouch(PointerAction.POINTER_ACTION_DOWN, 0, 10f, 20f))
            paced.handle(keyMapTouch(PointerAction.POINTER_ACTION_UP, 0, 10f, 20f))
        }
        repeat(20) { frames.frame() }
        // The first tap, then one tap for the nine the app could not have told apart.
        assertEquals(
            listOf(KeyMapTouchscreen.DOWN, KeyMapTouchscreen.UP, KeyMapTouchscreen.DOWN, KeyMapTouchscreen.UP),
            keyMapDevice.given.map { it.second },
        )
        assertTrue(keyMapDevice.given.all { it.first == first })
        assertTrue(!frames.wanted)
        // Moves that wait in a row are one move, to the newest place.
        paced.handle(keyMapTouch(PointerAction.POINTER_ACTION_DOWN, 1, 10f, 20f))
        for (step in 1..50) paced.handle(keyMapTouch(PointerAction.POINTER_ACTION_MOVE, 1, 10f + step, 20f))
        frames.frame()
        frames.frame()
        assertEquals(listOf(KeyMapTouchscreen.DOWN, KeyMapTouchscreen.MOVE), keyMapDevice.given.takeLast(2).map { it.second })
        assertEquals(160f to 70f, keyMapDevice.at.last())
    }

    @Test
    fun fr44_a_cancel_or_an_ended_task_leaves_nothing_held_back() {
        val first = PointerInput.KEY_MAP_POINTERS
        // A cancel goes at once and takes the waiting move with it.
        paced.handle(keyMapTouch(PointerAction.POINTER_ACTION_DOWN, 0, 10f, 20f))
        paced.handle(keyMapTouch(PointerAction.POINTER_ACTION_MOVE, 0, 40f, 20f))
        paced.handle(keyMapTouch(PointerAction.POINTER_ACTION_CANCEL, 0, 40f, 20f))
        assertEquals(listOf(first to KeyMapTouchscreen.DOWN, first to KeyMapTouchscreen.CANCEL), keyMapDevice.given)
        // A task that ends while a tap's lift and the next press wait: the touch is called
        // off, and the press that waited never goes.
        paced.handle(keyMapTouch(PointerAction.POINTER_ACTION_DOWN, 1, 10f, 20f))
        paced.handle(keyMapTouch(PointerAction.POINTER_ACTION_UP, 1, 10f, 20f))
        paced.handle(keyMapTouch(PointerAction.POINTER_ACTION_DOWN, 1, 10f, 20f))
        paced.retainTasks(emptySet())
        repeat(6) { frames.frame() }
        assertEquals(
            listOf(
                first to KeyMapTouchscreen.DOWN,
                first to KeyMapTouchscreen.CANCEL,
                first + 1 to KeyMapTouchscreen.DOWN,
                first + 1 to KeyMapTouchscreen.CANCEL,
            ),
            keyMapDevice.given,
        )
        assertTrue(!frames.wanted)
    }

    @Test
    fun fr44_a_window_that_goes_away_cancels_the_key_map_touches_on_it() {
        mapped.handle(keyMapTouch(PointerAction.POINTER_ACTION_DOWN, 0, 10f, 20f, taskId = 7))
        mapped.handle(keyMapTouch(PointerAction.POINTER_ACTION_DOWN, 1, 10f, 20f, taskId = 8))
        // Task 7's window goes: its touch is called off on the key map's device, task 8's stays.
        mapped.retainTasks(setOf(8))
        val first = PointerInput.KEY_MAP_POINTERS
        assertEquals(first to KeyMapTouchscreen.CANCEL, keyMapDevice.given.last())
        assertEquals(1, keyMapDevice.given.count { it.second == KeyMapTouchscreen.CANCEL })
        // Its lift, if the host still sends it, ends nothing more.
        mapped.handle(keyMapTouch(PointerAction.POINTER_ACTION_UP, 0, 10f, 20f, taskId = 8))
        assertEquals(1, keyMapDevice.given.count { it.first == first && it.second != KeyMapTouchscreen.DOWN })
        mapped.retainTasks(emptySet())
        assertEquals(first + 1 to KeyMapTouchscreen.CANCEL, keyMapDevice.given.last())
        assertTrue(injector.injected.isEmpty())
    }

    @Test
    fun fr44_a_window_that_goes_away_cancels_the_fingers_on_it() {
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 1, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 2, 20f, 10f))
        input.retainTasks(setOf(8))

        assertNothingRefused()
        val cancel = injector.injected.last()
        assertEquals(MotionEvent.ACTION_CANCEL, cancel.action)
        assertEquals(listOf(0, 1), cancel.pointers.map { it.id })
        assertTrue(!injector.holdsAnything)
    }

    @Test
    fun fr44_without_the_key_map_device_the_key_map_touches_as_fingers() {
        keyMapDevice.takes = false
        mapped.handle(keyMapTouch(PointerAction.POINTER_ACTION_DOWN, 0, 10f, 20f))
        mapped.handle(keyMapTouch(PointerAction.POINTER_ACTION_UP, 0, 10f, 20f))

        assertNothingRefused()
        assertEquals(listOf(MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP), actions())
        assertTrue(injector.injected.all { it.source == InputDevice.SOURCE_TOUCHSCREEN })
        assertEquals(1, log.lines.count { "key map's touchscreen" in it })
    }

    @Test
    fun fr44_touches_the_framework_still_holds_never_keep_the_pen_out() {
        // Three fingers down; their lifts are refused, as when the framework and the agent
        // fell out of step, so the framework still holds them and the agent does not.
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 11, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 12, 20f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 13, 30f, 10f))
        injector.refuse = true
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 11, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 12, 20f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 13, 30f, 10f))
        injector.refuse = false
        injector.injected.clear()

        // The pen hovers: what the framework holds is called off, exactly, and it hovers.
        val pen = PointerTool.POINTER_TOOL_PEN
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f, tool = pen))
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 6f, 5f, tool = pen))

        assertEquals(
            listOf(
                MotionEvent.ACTION_CANCEL,
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
                MotionEvent.ACTION_HOVER_MOVE,
            ),
            actions(),
        )
        assertEquals(listOf(0, 1, 2), injector.injected.first().pointers.map { it.id })
    }

    @Test
    fun fr44_touches_left_from_before_the_agent_started_never_keep_the_pen_out() {
        // The framework holds three fingers the agent never sent, as after the agent restarts
        // with a touch left down.
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 11, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 12, 20f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 13, 30f, 10f))
        injector.injected.clear()
        val restarted = PointerInput(injector, { bounds[it] }, log, mouse)

        val pen = PointerTool.POINTER_TOOL_PEN
        restarted.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f, tool = pen))

        val cancel = injector.injected.first()
        assertEquals(MotionEvent.ACTION_CANCEL, cancel.action)
        assertEquals(listOf(0, 1, 2), cancel.pointers.map { it.id })
        assertEquals(
            listOf(MotionEvent.ACTION_HOVER_ENTER, MotionEvent.ACTION_HOVER_MOVE),
            actions().drop(1),
        )
    }

}
