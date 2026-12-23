package io.github.thisisthepy.dsa.agent.storage

import io.github.thisisthepy.dsa.agent.AGENT
import io.github.thisisthepy.dsa.agent.Agent
import io.github.thisisthepy.dsa.agent.FakeActions
import io.github.thisisthepy.dsa.agent.FakeEndpoint
import io.github.thisisthepy.dsa.agent.FakeInjector
import io.github.thisisthepy.dsa.agent.FakeLocator
import io.github.thisisthepy.dsa.agent.FakeScheduler
import io.github.thisisthepy.dsa.agent.FakeTasks
import io.github.thisisthepy.dsa.agent.FakeWindowing
import io.github.thisisthepy.dsa.agent.RecordingLog
import io.github.thisisthepy.dsa.control.v1.CheckData
import io.github.thisisthepy.dsa.control.v1.DataChecked
import io.github.thisisthepy.dsa.control.v1.Envelope
import java.io.IOException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class DataCheckTest {
    private class FakeData(
        var apps: Map<String, String> = emptyMap(),
        val unreadable: Set<String> = emptySet(),
        val onRead: FakeData.(String) -> Unit = {},
    ) : AppData {
        private val waiting = mutableListOf<() -> Unit>()
        val read = mutableListOf<String>()

        fun unlock() = waiting.forEach { it() }

        override fun whenUnlocked(ready: () -> Unit) {
            waiting += ready
        }
        override fun fileSystem() = 0x4ccfe82443325efaL
        override fun installed() = apps
        override fun read(path: String) {
            onRead(path)
            read += path
            if (path in unreadable) throw IOException("Input/output error")
        }
    }

    private val scheduler = FakeScheduler()
    private val locator = FakeLocator()
    private val daemon = FakeEndpoint()
    private val log = RecordingLog()

    private fun asked(data: AppData) {
        locator.up = daemon
        val agent = Agent(
            AGENT, FakeTasks(), FakeActions(), locator, FakeWindowing(), FakeInjector(), scheduler, log,
            appData = data,
        )
        agent.start()
        scheduler.runDue()
        daemon.deliver(
            Envelope.newBuilder().setCheckData(CheckData.getDefaultInstance()).build().toByteArray(),
        )
        scheduler.runDue()
    }

    private fun answers(): List<DataChecked> =
        daemon.sentMessages().filter { it.hasDataChecked() }.map { it.dataChecked }

    @Test
    fun fr56_the_data_counts_as_opened_once_it_is_unlocked_and_every_app_was_read() {
        val data = FakeData(mapOf("a.one" to "/data/app/a/base.apk", "b.two" to "/data/app/b/base.apk"))
        asked(data)
        assertTrue("nothing is said while the storage is locked", answers().isEmpty())
        data.unlock()
        val answer = answers().single()
        assertEquals("", answer.problem)
        assertEquals(2, answer.apps)
        assertEquals(0x4ccfe82443325efaL, answer.fileSystem)
        assertEquals(listOf("/data/app/a/base.apk", "/data/app/b/base.apk"), data.read)
    }

    @Test
    fun fr56_an_app_whose_files_cannot_be_read_is_named() {
        val path = "/data/app/a/base.apk"
        val data = FakeData(mapOf("a.one" to path), setOf(path))
        asked(data)
        data.unlock()
        assertEquals("a.one: Input/output error", answers().single().problem)
    }

    @Test
    fun fr56_an_app_removed_while_it_is_checked_is_no_problem() {
        val path = "/data/app/a/base.apk"
        val data = FakeData(mapOf("a.one" to path), setOf(path)) { apps = emptyMap() }
        asked(data)
        data.unlock()
        assertEquals("", answers().single().problem)
    }
}
