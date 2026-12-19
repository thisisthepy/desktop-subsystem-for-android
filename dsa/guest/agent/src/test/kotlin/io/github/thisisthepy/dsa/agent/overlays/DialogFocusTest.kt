package io.github.thisisthepy.dsa.agent.overlays

import io.github.thisisthepy.dsa.agent.FakeInjector
import io.github.thisisthepy.dsa.agent.RecordingLog
import io.github.thisisthepy.dsa.agent.input.KeyInput
import io.github.thisisthepy.dsa.control.v1.KeyAction
import io.github.thisisthepy.dsa.control.v1.KeyEvent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import android.view.KeyEvent as AndroidKey

/**
 * The keys go to a dialog of the system (an app not responding) while the user works in its
 * desktop window, and to the task the user works in otherwise, through the same key path the
 * agent uses ([KeyInput]).
 */
class DialogFocusTest {
    private val injector = FakeInjector()
    private val log = RecordingLog()

    /** Firefox's task 42 and YouTube's task 15; the ANR dialog about Firefox is the first overlay. */
    private val dialogs = mutableMapOf(DIALOG to "965d7ce")
    private val focusedTasks = mutableSetOf(15)
    private val given = mutableListOf<String?>()
    private val taskFocus = mutableListOf<Int>()
    private val focus = DialogFocus(
        dialogWindow = { id -> dialogs[id] },
        giveKeys = { window ->
            given += window
            true
        },
        focusTask = { taskId ->
            taskFocus += taskId
            focusedTasks.clear()
            focusedTasks += taskId
            true
        },
    )
    private val keys = KeyInput(
        injector,
        { id -> id in setOf(15, 42) || id in dialogs },
        { id -> focus.holds(id) { it in focusedTasks } },
        focus::focus,
        log,
    )

    private fun press(keyCode: Int, taskId: Int) {
        for (action in listOf(KeyAction.KEY_ACTION_DOWN, KeyAction.KEY_ACTION_UP)) {
            keys.handle(
                KeyEvent.newBuilder().setTaskId(taskId).setAction(action).setKeyCode(keyCode).build(),
            )
        }
    }

    @Test
    fun fr41_wait_and_close_app_work_by_keyboard() {
        // The dialog opened: it does not take the keys from YouTube, where the user types.
        press(AndroidKey.KEYCODE_A, 15)
        assertTrue(given.isEmpty())
        assertTrue(taskFocus.isEmpty())

        // The user works in the dialog's window: Tab to Wait, Enter presses it.
        press(AndroidKey.KEYCODE_TAB, DIALOG)
        press(AndroidKey.KEYCODE_ENTER, DIALOG)
        assertEquals(listOf<String?>("965d7ce"), given)
        assertEquals(DIALOG, focus.focused)
        assertEquals(
            listOf(AndroidKey.KEYCODE_A, AndroidKey.KEYCODE_A, AndroidKey.KEYCODE_TAB, AndroidKey.KEYCODE_TAB,
                AndroidKey.KEYCODE_ENTER, AndroidKey.KEYCODE_ENTER),
            injector.keys.map { it.keyCode },
        )

        // The system removed it (Wait): its focus is gone with it.
        dialogs.clear()
        focus.gone()
        assertNull(focus.focused)
    }

    @Test
    fun fr41_a_system_dialog_does_not_block_input_to_other_tasks() {
        press(AndroidKey.KEYCODE_ENTER, DIALOG)
        assertEquals(DIALOG, focus.focused)
        // The user goes to YouTube's window and types: the dialog gives the keys back first,
        // then YouTube's task takes the focus, though the guest last said it was focused.
        press(AndroidKey.KEYCODE_A, 15)
        assertEquals(listOf<String?>("965d7ce", null), given)
        assertEquals(listOf(15), taskFocus)
        assertNull(focus.focused)
        assertFalse(focus.holds(DIALOG) { true })

        // A press in a task's window takes them back as well.
        press(AndroidKey.KEYCODE_ENTER, DIALOG)
        focus.release()
        assertEquals(listOf<String?>("965d7ce", null, "965d7ce", null), given)
        // With no dialog holding them, releasing asks nothing.
        focus.release()
        assertEquals(4, given.size)
    }

    private companion object {
        const val DIALOG = OverlayRules.FIRST_ID
    }
}
