package io.github.thisisthepy.dsa.agent.overlays

/**
 * Makes the guest's key focus follow the desktop window the user works in while a dialog of
 * the system (an app not responding, an app that keeps stopping) is up.
 *
 * Every app's task is on the guest's default display, and such a dialog is above all of them.
 * The framework keeps it focusable, so its buttons (Wait, Close app) work from the keyboard,
 * but lets it take the keys only while it is given them (the window manager's shell command
 * dsa-dialog-focus); otherwise it would take the keys from the task the user types in. The
 * host sends each key and each press with the ID of the window it came from, so the guest's
 * focus moves with the user's input:
 *
 * - a key for a dialog's window gives that dialog the keys ([focus] with the dialog's ID);
 * - a key for a task, or a press in a task's window, takes them back from the dialog first,
 *   and only then gives the task the focus as before ([focus] with the task's ID, [release]).
 *
 * The framework drops the focus of a dialog it removes (Wait, Close app) by itself; [gone]
 * forgets it.
 *
 * Not thread safe: the agent calls it from one thread.
 */
class DialogFocus(
    /** What the window manager names the system dialog with this overlay ID by; null for any other ID. */
    private val dialogWindow: (Int) -> String?,
    /** Gives the dialog of this window name the keys, or no dialog with null; false when refused. */
    private val giveKeys: (String?) -> Boolean,
    /** Gives the task the input focus; false when the framework refused. */
    private val focusTask: (Int) -> Boolean,
) {
    /** The overlay ID of the dialog that has the keys, if one has. */
    var focused: Int? = null
        private set

    /** Whether [id] is a system dialog the host shows. */
    fun isDialog(id: Int): Boolean = dialogWindow(id) != null

    /**
     * Whether [id] has the keys: a dialog that was given them, or a task that the guest last
     * said is focused ([taskFocused]) while no dialog has them.
     */
    fun holds(id: Int, taskFocused: (Int) -> Boolean): Boolean =
        if (isDialog(id)) focused == id else focused == null && taskFocused(id)

    /** Gives [id] the keys: a dialog through the window manager, a task after any dialog lets go. */
    fun focus(id: Int): Boolean {
        val name = dialogWindow(id)
        if (name != null) {
            if (!giveKeys(name)) return false
            focused = id
            return true
        }
        release()
        return focusTask(id)
    }

    /** The user acts in a task's window: a dialog that had the keys gives them up. */
    fun release() {
        if (focused == null) return
        // A refused call leaves the dialog with the keys, and the next key or press for a task
        // asks again.
        if (giveKeys(null)) focused = null
    }

    /** The dialog that had the keys is gone; the framework moved the focus itself. */
    fun gone() {
        val id = focused ?: return
        if (!isDialog(id)) focused = null
    }
}
