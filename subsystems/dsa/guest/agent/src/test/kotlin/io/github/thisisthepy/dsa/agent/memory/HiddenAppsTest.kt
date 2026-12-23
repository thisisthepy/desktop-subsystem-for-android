package io.github.thisisthepy.dsa.agent.memory

import io.github.thisisthepy.dsa.agent.FakeScheduler
import io.github.thisisthepy.dsa.agent.RecordingLog
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** The activity manager's trims as the agent sees them; [refusal] is why it sends none. */
class FakeAppMemory : AppMemoryPort {
    val trims = mutableListOf<String>()
    var refusal: String? = null

    override fun trim(packageName: String, level: TrimLevel) {
        trims += "$level $packageName"
        refusal?.let { throw IllegalStateException(it) }
    }
}

class HiddenAppsTest {
    private val port = FakeAppMemory()
    private val scheduler = FakeScheduler()
    private val log = RecordingLog()
    private val playing = mutableSetOf<String>()
    private val foreground = mutableSetOf<String>()
    private val failing = mutableSetOf<String>()

    /** What Android calls when a player or a foreground service changed, once it was asked. */
    private var busyChanged: (() -> Unit)? = null
    private var followed = 0
    private val apps = HiddenApps(
        port,
        scheduler,
        log,
        clock = { scheduler.now },
        playing = { playing },
        hasForegroundService = {
            if (it in failing) throw IllegalStateException("the activity manager did not answer")
            it in foreground
        },
        ownPackage = AGENT,
        followBusy = { changed ->
            followed++
            busyChanged = changed
        },
    )

    @Test
    fun nfr1_an_app_going_out_of_sight_is_logged_once_for_each_spell() {
        apps.tasks(mapOf(3 to NOTES, 5 to MUSIC))
        apps.shown(setOf(3))
        apps.tasks(mapOf(3 to NOTES, 5 to MUSIC))
        apps.shown(setOf(3))
        val line = "info: $MUSIC is out of the user's sight (the host says none of its windows can be seen); " +
            "it is sent TRIM_MEMORY_UI_HIDDEN after 10 s, and TRIM_MEMORY_BACKGROUND after 120 s " +
            "unless it plays audio or runs a foreground service"
        assertEquals(log.lines.toString(), 1, log.lines.count { it == line })
        apps.shown(setOf(3, 5))
        apps.shown(setOf(3))
        assertEquals(2, log.lines.count { it == line })
    }

    @Test
    fun nfr1_a_hidden_app_receives_ui_hidden_after_ten_seconds_and_background_after_two_minutes() {
        apps.tasks(mapOf(3 to NOTES, 5 to MUSIC))
        apps.shown(setOf(3, 5))
        scheduler.advance(10 * 60_000L)
        assertEquals(emptyList<String>(), port.trims)
        // Task 5's window is minimized or covered.
        apps.shown(setOf(3))
        scheduler.advance(9_999L)
        assertEquals(emptyList<String>(), port.trims)
        scheduler.advance(1)
        assertEquals(listOf("HIDDEN $MUSIC"), port.trims)
        scheduler.advance(109_999L)
        assertEquals(listOf("HIDDEN $MUSIC"), port.trims)
        scheduler.advance(1)
        assertEquals(listOf("HIDDEN $MUSIC", "BACKGROUND $MUSIC"), port.trims)
        // Nothing more is sent, and nothing waits on the clock.
        assertEquals(0, scheduler.waiting)
        // Seen again, nothing is undone; hidden again, it is trimmed again.
        apps.shown(setOf(3, 5))
        scheduler.advance(60_000L)
        apps.shown(setOf(3))
        scheduler.advance(HiddenApps.HIDDEN_AFTER_MILLIS)
        assertEquals(3, port.trims.size)
        // Seen again within two minutes, it is not sent the background level.
        apps.shown(setOf(3, 5))
        scheduler.advance(10 * 60_000L)
        assertEquals(3, port.trims.size)
    }

    @Test
    fun nfr1_an_app_playing_audio_or_with_a_foreground_service_gets_only_ui_hidden() {
        apps.tasks(mapOf(3 to NOTES, 5 to MUSIC, 7 to MAPS, 9 to MAIL))
        playing += MUSIC
        foreground += MAPS
        failing += MAIL
        apps.screen(false)
        scheduler.advance(HiddenApps.BACKGROUND_AFTER_MILLIS)
        // With no window shown every app is hidden. An app whose state could not be looked up
        // counts as busy.
        assertEquals(
            listOf("HIDDEN $MUSIC", "HIDDEN $MAIL", "HIDDEN $MAPS", "HIDDEN $NOTES", "BACKGROUND $NOTES"),
            port.trims,
        )
        val kept = "from TRIM_MEMORY_BACKGROUND"
        assertEquals(1, log.lines.count { it == "info: kept hidden $MUSIC $kept: it plays audio" })
        assertEquals(1, log.lines.count { it == "info: kept hidden $MAPS $kept: it runs a foreground service" })
        assertEquals(1, log.lines.count { it == "info: kept hidden $MAIL $kept: it runs a foreground service" })
    }

    @Test
    fun nfr3_a_busy_hidden_app_is_not_looked_at_while_nothing_changes() {
        apps.tasks(mapOf(3 to NOTES, 5 to MUSIC))
        playing += MUSIC
        apps.screen(false)
        scheduler.advance(HiddenApps.BACKGROUND_AFTER_MILLIS)
        assertEquals(listOf("HIDDEN $MUSIC", "HIDDEN $NOTES", "BACKGROUND $NOTES"), port.trims)
        assertEquals(0, scheduler.waiting)
        scheduler.advance(60 * 60_000L)
        assertEquals(3, port.trims.size)
    }

    @Test
    fun nfr3_each_change_of_the_players_or_services_looks_at_a_busy_app_once() {
        apps.tasks(mapOf(5 to MUSIC, 7 to MAPS))
        playing += MUSIC
        foreground += MAPS
        apps.screen(false)
        assertEquals("asked only once an app is kept", 0, followed)
        scheduler.advance(HiddenApps.BACKGROUND_AFTER_MILLIS)
        // A change that leaves them busy logs nothing more and sends nothing.
        busyChanged!!()
        scheduler.runDue()
        assertEquals(1, log.lines.count { it == "info: kept hidden $MUSIC from TRIM_MEMORY_BACKGROUND: it plays audio" })
        assertEquals(2, port.trims.size)
        // The music stops: Android says so, and the app is sent the background level at once.
        playing.clear()
        busyChanged!!()
        scheduler.runDue()
        assertEquals("BACKGROUND $MUSIC", port.trims.last())
        assertEquals(3, port.trims.size)
        // The foreground service ends.
        foreground.clear()
        busyChanged!!()
        scheduler.runDue()
        assertEquals("BACKGROUND $MAPS", port.trims.last())
        assertEquals(4, port.trims.size)
        // Nothing is kept now: a change looks at nothing.
        busyChanged!!()
        scheduler.advance(60 * 60_000L)
        assertEquals(4, port.trims.size)
        assertEquals(1, followed)
    }

    @Test
    fun nfr1_the_agent_is_never_trimmed() {
        apps.tasks(mapOf(1 to AGENT, 3 to NOTES))
        apps.shown(emptySet())
        scheduler.advance(HiddenApps.BACKGROUND_AFTER_MILLIS)
        assertEquals(listOf("HIDDEN $NOTES", "BACKGROUND $NOTES"), port.trims)
    }

    @Test
    fun nfr1_until_the_host_says_which_windows_are_seen_every_task_counts_as_seen() {
        apps.tasks(mapOf(3 to NOTES))
        scheduler.advance(10 * 60_000L)
        assertEquals(emptyList<String>(), port.trims)
    }

    @Test
    fun nfr1_a_task_opened_after_the_hosts_last_word_counts_as_seen() {
        // NAVER reopened as task 148 on build 1.0.1-dev.12 was logged out of sight as its
        // window opened: the host's last list of seen windows predated the task.
        apps.tasks(mapOf(3 to NOTES))
        apps.shown(setOf(3))
        apps.tasks(mapOf(3 to NOTES, 148 to MAPS))
        assertTrue(log.lines.toString(), log.lines.none { it.startsWith("info: $MAPS is out of the user's sight") })
        // The host's next word counts.
        apps.shown(setOf(3))
        assertTrue(log.lines.toString(), log.lines.any { it.startsWith("info: $MAPS is out of the user's sight") })
    }

    @Test
    fun nfr1_a_refused_trim_is_logged_with_the_activity_managers_reason_and_the_next_still_goes() {
        port.refusal = "Error: Process has no app thread"
        apps.tasks(mapOf(3 to NOTES, 5 to MUSIC))
        apps.shown(emptySet())
        scheduler.advance(HiddenApps.BACKGROUND_AFTER_MILLIS)
        assertEquals(listOf("HIDDEN $MUSIC", "HIDDEN $NOTES", "BACKGROUND $MUSIC", "BACKGROUND $NOTES"), port.trims)
        for (level in listOf("TRIM_MEMORY_UI_HIDDEN", "TRIM_MEMORY_BACKGROUND")) {
            assertEquals(
                log.lines.toString(),
                1,
                log.lines.count { it.startsWith("warn: the activity manager did not send $MUSIC $level") },
            )
        }
    }

    private companion object {
        const val AGENT = "io.github.thisisthepy.dsa.agent"
        const val NOTES = "org.example.notes"
        const val MUSIC = "com.spotify.music"
        const val MAPS = "org.example.maps"
        const val MAIL = "org.example.mail"
    }
}
