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
        val mouse = GuestMouse(daemon, { 5f to 5f }, { 800 to 600 }, RecordingLog())
        mouse.moveTo(10f, 10f, 1)
        assertTrue(mouse.park())
        assertEquals(Triple(799f, 599f, 0), daemon.moves().last())
        assertEquals(0, daemon.buttons)
    }
}
