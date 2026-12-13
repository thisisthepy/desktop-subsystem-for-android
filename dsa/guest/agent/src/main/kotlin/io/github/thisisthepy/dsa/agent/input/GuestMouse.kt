package io.github.thisisthepy.dsa.agent.input

import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.windowing.TaskArea

/** The control daemon's `mouse` call, which reports on the guest's mouse device. */
fun interface MouseChannel {
    /**
     * One call: [kind] ([MOVE_TO], [PLACE] or [CAPTURED]) with ([x], [y]), the buttons down
     * after it ([buttons], MotionEvent.BUTTON_PRIMARY, BUTTON_SECONDARY and BUTTON_TERTIARY) and
     * the wheels' turn in 120ths of a notch. False when there is no daemon to call. Throws
     * IllegalStateException for a move to a place before the daemon knows where the pointer
     * is, and any other exception when the daemon refused.
     */
    fun mouse(kind: Int, x: Float, y: Float, buttons: Int, wheel: Int, hwheel: Int): Boolean

    companion object {
        /** The pointer goes to (x, y), pixels of the display. */
        const val MOVE_TO = 0

        /** The pointer is at (x, y): the framework says so. */
        const val PLACE = 1

        /** The mouse moved by (x, y) pixels under pointer capture. */
        const val CAPTURED = 2
    }
}

/** Where the framework's own mouse pointer is on the default display. */
fun interface CursorPosition {
    /** The pointer's place in display pixels; null when the framework has no pointer yet. */
    fun read(): Pair<Float, Float>?
}

/**
 * The guest's mouse, a real input device the control daemon keeps ("DSA mouse"), as the agent
 * drives it.
 *
 * The host's mouse moves Android's own pointer: hover, buttons, drags and the wheel reach the
 * window under it as a mouse's events, from a mouse device, and a window that holds pointer
 * capture gets the mouse's relative motion. The daemon turns each call into the device's
 * relative motion from where the pointer is, which it keeps. Where the pointer starts is the
 * framework's to say: when the daemon does not know it (it started again, the agent did, or
 * capture ended), a move to a place is refused, and this class reads the place from the
 * framework ([CursorPosition]), gives it to the daemon, and moves once more. A display that
 * changes may move the pointer too, so [displayChanged] gives the daemon the place again.
 *
 * The host draws its own cursor, and the guest's is hidden. When the host's pointer leaves the
 * guest's windows, [park] moves the guest's pointer to the display's bottom right pixel, in the
 * strip no task may cover ([TaskArea]), so no window keeps a hover the user no longer sees.
 *
 * Not thread safe: the agent calls it from its input thread.
 */
class GuestMouse(
    private val channel: MouseChannel,
    private val cursor: CursorPosition,
    /** The default display's size in pixels; null while it is not known. */
    private val displaySize: () -> Pair<Int, Int>?,
    private val log: Log,
) {
    /** The buttons down, as last given to the daemon. */
    var buttons = 0
        private set

    private var failing = false

    /** The kinds of trouble already said, so each is said once. */
    private val said = HashSet<String>()

    /**
     * Moves the pointer to ([x], [y]) on the display, within it, with [buttons] down after the
     * move and the wheels turned by [vscroll] and [hscroll] notches (positive up and right).
     * False when the daemon did not take it.
     */
    fun moveTo(x: Float, y: Float, buttons: Int, vscroll: Float = 0f, hscroll: Float = 0f): Boolean {
        if (!x.isFinite() || !y.isFinite()) return false
        val (width, height) = displaySize() ?: return false
        if (width <= 0 || height <= 0) return false
        val atX = x.coerceIn(0f, (width - 1).toFloat())
        val atY = y.coerceIn(0f, (height - 1).toFloat())
        val wheel = wheel(vscroll)
        val hwheel = wheel(hscroll)
        val wanted = buttons and BUTTONS
        return try {
            call(MouseChannel.MOVE_TO, atX, atY, wanted, wheel, hwheel)
        } catch (e: IllegalStateException) {
            // The daemon does not know where the pointer is: the framework says, and the move
            // goes once more.
            place() && try {
                call(MouseChannel.MOVE_TO, atX, atY, wanted, wheel, hwheel)
            } catch (again: IllegalStateException) {
                refused("the guest's mouse still has no place after the framework gave one", again)
            }
        }
    }

    /**
     * The mouse moved by ([dx], [dy]) under pointer capture, with [buttons] down after it and the
     * wheels turned by [vscroll] and [hscroll] notches. False when the daemon did not take it.
     */
    fun captured(dx: Float, dy: Float, buttons: Int, vscroll: Float = 0f, hscroll: Float = 0f): Boolean {
        val x = if (dx.isFinite()) dx else 0f
        val y = if (dy.isFinite()) dy else 0f
        return try {
            call(MouseChannel.CAPTURED, x, y, buttons and BUTTONS, wheel(vscroll), wheel(hscroll))
        } catch (e: IllegalStateException) {
            refused("the guest's mouse refused captured motion", e)
        }
    }

    /**
     * Releases every button down and moves the pointer to the parking spot ([parkingSpot]),
     * where it hovers over no task. False when the daemon did not take it.
     */
    fun park(): Boolean {
        val (width, height) = displaySize() ?: return false
        val (x, y) = parkingSpot(width, height)
        return moveTo(x.toFloat(), y.toFloat(), 0)
    }

    /** The display changed, and the framework may have moved its pointer: its place is read again. */
    fun displayChanged() {
        place()
    }

    /**
     * Tells the daemon where the framework's pointer is. When the framework has none yet, the
     * pointer goes to the display's top left corner, where any pointer stops, and is placed
     * there. False when the daemon did not take it.
     */
    private fun place(): Boolean {
        val read = cursor.readQuietly()
        return try {
            if (read != null) {
                call(MouseChannel.PLACE, read.first, read.second, buttons, 0, 0)
            } else {
                call(MouseChannel.CAPTURED, -FAR, -FAR, buttons, 0, 0) &&
                    call(MouseChannel.PLACE, 0f, 0f, buttons, 0, 0)
            }
        } catch (e: IllegalStateException) {
            refused("the guest's mouse refused its place", e)
        }
    }

    private fun CursorPosition.readQuietly(): Pair<Float, Float>? = try {
        read()?.takeIf { (x, y) -> x.isFinite() && y.isFinite() }
    } catch (e: Exception) {
        if (said.add("cursor")) log.warn("could not read where the framework's mouse pointer is", e)
        null
    }

    /**
     * One call to the daemon. Throws IllegalStateException when the daemon does not know the
     * pointer's place; false when there is no daemon or it refused, which is said once.
     */
    private fun call(kind: Int, x: Float, y: Float, buttons: Int, wheel: Int, hwheel: Int): Boolean {
        val taken = try {
            channel.mouse(kind, x, y, buttons, wheel, hwheel)
        } catch (e: IllegalStateException) {
            throw e
        } catch (e: Exception) {
            if (!failing) log.warn("the guest's mouse refused the host's mouse", e)
            failing = true
            return false
        }
        if (taken) {
            failing = false
            this.buttons = buttons
        }
        return taken
    }

    private fun refused(what: String, error: Exception): Boolean {
        if (said.add(what)) log.warn(what, error)
        return false
    }

    companion object {
        /** The buttons the device presses, as MotionEvent numbers them. */
        const val BUTTONS = 0x1 or 0x2 or 0x4

        /** One notch of a wheel, in the device's high resolution steps. */
        const val NOTCH = 120

        /** Far enough to reach a corner of any display. */
        private const val FAR = 1_000_000f

        /** [notches] of a wheel as the device's 120ths. */
        fun wheel(notches: Float): Int =
            if (notches.isFinite()) Math.round(notches * NOTCH).coerceIn(-1_000_000, 1_000_000) else 0

        /**
         * Where the pointer parks on a [width] by [height] display: its bottom right pixel, in
         * the strip no task may cover ([TaskArea]).
         */
        fun parkingSpot(width: Int, height: Int): Pair<Int, Int> = (width - 1).coerceAtLeast(0) to
            (height - 1).coerceAtLeast(0)
    }
}
