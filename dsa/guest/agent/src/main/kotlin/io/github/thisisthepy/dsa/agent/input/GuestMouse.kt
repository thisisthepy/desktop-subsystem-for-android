package io.github.thisisthepy.dsa.agent.input

import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.windowing.TaskArea

/** The control daemon's `mouse` call, which reports on the guest's mouse device. */
fun interface MouseChannel {
    /**
     * One call: [kind] ([MOVE_TO] or [CAPTURED]) with ([x], [y]), the buttons down
     * after it ([buttons], MotionEvent.BUTTON_PRIMARY, BUTTON_SECONDARY and BUTTON_TERTIARY) and
     * the wheels' turn in 120ths of a notch. False when there is no daemon to call. Throws
     * when the daemon refused.
     */
    fun mouse(kind: Int, x: Float, y: Float, buttons: Int, wheel: Int, hwheel: Int): Boolean

    companion object {
        /** The pointer goes to (x, y), pixels of the display. */
        const val MOVE_TO = 0

        /** The mouse moved by (x, y) pixels under pointer capture. */
        const val CAPTURED = 2
    }
}

/**
 * The guest's mouse, a real input device the control daemon keeps ("DSA mouse"), as the agent
 * drives it.
 *
 * The host's mouse moves Android's own pointer: hover, buttons, drags and the wheel reach the
 * window under it as a mouse's events, from a mouse device, and a window that holds pointer
 * capture gets the mouse's relative motion. The device says at which pixel of the display the
 * pointer is, not how far it went, so nothing has to know where it was before: after a lost
 * report, a capture, a display that changed or a restart of the daemon or the agent, the next
 * event is at its place.
 *
 * The host draws its own cursor, and the guest's is hidden. When the host's pointer leaves the
 * guest's windows, [park] moves the guest's pointer to the display's bottom right pixel, in the
 * strip no task may cover ([TaskArea]), so no window keeps a hover the user no longer sees.
 *
 * Not thread safe: the agent calls it from its input thread.
 */
class GuestMouse(
    private val channel: MouseChannel,
    /** The default display's size in pixels; null while it is not known. */
    private val displaySize: () -> Pair<Int, Int>?,
    private val log: Log,
) {
    /** The buttons down, as last given to the daemon. */
    var buttons = 0
        private set

    private var failing = false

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
        return call(MouseChannel.MOVE_TO, atX, atY, buttons and BUTTONS, wheel(vscroll), wheel(hscroll))
    }

    /**
     * The mouse moved by ([dx], [dy]) under pointer capture, with [buttons] down after it and the
     * wheels turned by [vscroll] and [hscroll] notches. False when the daemon did not take it.
     */
    fun captured(dx: Float, dy: Float, buttons: Int, vscroll: Float = 0f, hscroll: Float = 0f): Boolean {
        val x = if (dx.isFinite()) dx else 0f
        val y = if (dy.isFinite()) dy else 0f
        return call(MouseChannel.CAPTURED, x, y, buttons and BUTTONS, wheel(vscroll), wheel(hscroll))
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

    /** One call to the daemon; false when there is no daemon or it refused, which is said once. */
    private fun call(kind: Int, x: Float, y: Float, buttons: Int, wheel: Int, hwheel: Int): Boolean {
        val taken = try {
            channel.mouse(kind, x, y, buttons, wheel, hwheel)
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

    companion object {
        /** The buttons the device presses, as MotionEvent numbers them. */
        const val BUTTONS = 0x1 or 0x2 or 0x4

        /** One notch of a wheel, in the device's high resolution steps. */
        const val NOTCH = 120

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
