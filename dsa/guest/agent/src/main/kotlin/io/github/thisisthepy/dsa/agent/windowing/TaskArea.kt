package io.github.thisisthepy.dsa.agent.windowing

/**
 * The part of the guest's display tasks may cover: all of it but a strip of [PARK_RESERVE]
 * pixels on the right and at the bottom. The host makes the display that much larger than the
 * largest task its monitors need, so no window loses a pixel, and the guest's mouse pointer
 * parks in the strip while the host's pointer is over none of the guest's windows: there it
 * hovers over no task, even one as large as the whole area.
 */
object TaskArea {
    /** The strip's width on the right and height at the bottom, in pixels. */
    const val PARK_RESERVE = 1

    /** The area tasks may cover on a display of [display]. */
    fun of(display: Size): Size =
        Size(maxOf(1, display.width - PARK_RESERVE), maxOf(1, display.height - PARK_RESERVE))
}
