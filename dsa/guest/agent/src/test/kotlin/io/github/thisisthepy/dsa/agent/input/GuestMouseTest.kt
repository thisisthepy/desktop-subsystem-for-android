package io.github.thisisthepy.dsa.agent.input

import io.github.thisisthepy.dsa.agent.FakeMouseChannel
import io.github.thisisthepy.dsa.agent.RecordingLog
import io.github.thisisthepy.dsa.agent.tasks.TaskBounds
import io.github.thisisthepy.dsa.agent.windowing.Size
import io.github.thisisthepy.dsa.agent.windowing.TaskArea
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class GuestMouseTest {
    @Test
    fun fr5_the_wheel_goes_in_120ths_of_a_notch() {
        assertEquals(120, GuestMouse.wheel(1f))
        assertEquals(-60, GuestMouse.wheel(-0.5f))
        assertEquals(15, GuestMouse.wheel(0.125f))
        assertEquals(0, GuestMouse.wheel(Float.NaN))
    }

    @Test
    fun fr5_parking_always_succeeds_because_no_task_can_cover_the_parking_spot() {
        // Every display size, down to one pixel: the spot lies in the display and outside the
        // area tasks may cover, so even a task as large as that whole area leaves it free.
        for ((width, height) in listOf(1 to 1, 2 to 2, 800 to 600, 1920 to 1080, 16384 to 16384)) {
            val (x, y) = GuestMouse.parkingSpot(width, height)
            assertTrue(x in 0 until width && y in 0 until height)
            if (width > 1 && height > 1) {
                val area = TaskArea.of(Size(width, height))
                val largest = TaskBounds(0, 0, area.width, area.height)
                assertFalse(x in largest.left until largest.right && y in largest.top until largest.bottom)
            }
        }

        // With the buttons held, parking releases them and moves the pointer to the spot.
        val daemon = FakeMouseChannel()
        val mouse = GuestMouse(daemon, { 800 to 600 }, RecordingLog())
        mouse.moveTo(10f, 10f, 1)
        assertTrue(mouse.park())
        assertEquals(Triple(799f, 599f, 0), daemon.moves().last())
        assertEquals(0, daemon.buttons)
    }

    @Test
    fun fr5_every_pixel_of_the_largest_display_is_given_as_it_is() {
        val daemon = FakeMouseChannel()
        val mouse = GuestMouse(daemon, { 16384 to 16384 }, RecordingLog())
        for (pixel in listOf(0, 1, 8191, 16382, 16383)) {
            assertTrue(mouse.moveTo(pixel.toFloat(), pixel.toFloat(), 0))
            assertEquals(pixel to pixel, daemon.place)
        }
    }

    @Test
    fun fr5_a_display_of_another_size_bounds_the_next_event() {
        // The host makes the display larger when a window opens on a second monitor.
        var display = 1200 to 800
        val daemon = FakeMouseChannel()
        val mouse = GuestMouse(daemon, { display }, RecordingLog())
        mouse.moveTo(5000f, 700f, 0)
        assertEquals(1199 to 700, daemon.place)
        display = 6000 to 2160
        mouse.moveTo(5000f, 700f, 1)
        assertEquals(5000 to 700, daemon.place)
        assertEquals(2, daemon.calls.size)
    }
}
