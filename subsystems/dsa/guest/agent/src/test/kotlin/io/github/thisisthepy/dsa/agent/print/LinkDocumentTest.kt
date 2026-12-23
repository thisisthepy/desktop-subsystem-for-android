package io.github.thisisthepy.dsa.agent.print

import java.nio.ByteBuffer
import java.nio.ByteOrder
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Test

class LinkDocumentTest {
    @Test
    fun fr26_one_link_memory_has_room_for_the_largest_document_in_whole_pieces() {
        assertEquals(LinkDocument.SLOTS_START + HostPrinter.MAX_DOCUMENT_BYTES, LinkDocument.BYTES)
        // The kernel lends a link's memory in pieces of 64 KiB.
        assertEquals(0L, LinkDocument.BYTES % (64 * 1024))
    }

    @Test
    fun fr26_the_memory_carries_the_header_and_the_document_after_it() {
        val whole = ByteBuffer.allocate(LinkDocument.SLOTS_START.toInt() + 16)
        LinkDocument.writeHeader(whole, 0x77, whole.capacity().toLong())
        val header = whole.duplicate().order(ByteOrder.LITTLE_ENDIAN)
        val magic = ByteArray(8).also { header.get(it) }
        assertArrayEquals("DSAPDOC1".toByteArray(), magic)
        assertEquals(0x77L, header.getLong())
        assertEquals(whole.capacity().toLong(), header.getLong())
        assertEquals(16, LinkDocument.room(whole).remaining())
        val naming = ByteBuffer.wrap(LinkDocument.naming(0x77)).order(ByteOrder.LITTLE_ENDIAN)
        assertEquals(8, naming.remaining())
        assertEquals(0x77L, naming.getLong())
    }
}
