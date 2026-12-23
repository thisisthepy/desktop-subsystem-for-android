package io.github.thisisthepy.dsa.agent.print

import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * How a print document's memory is laid out through the host's `print` link, where the guest's
 * kernel is a program of the host: one connection's memory per document, which the window
 * manager takes. The window manager keeps the same rules (`dsx_hal::print_link`).
 *
 * The agent cannot know how large an app's document is before the app has written it, so the
 * memory has room for the largest one. That costs only what is written: the kernel commits each
 * piece of a link's memory when it is first touched, and all of it goes back when it is let go.
 */
object LinkDocument {
    /** Where the document starts: the header has the first 64 KiB to itself. */
    const val SLOTS_START = 64L * 1024

    /** How many bytes the agent maps: the header's and room for the largest document. */
    const val BYTES = SLOTS_START + HostPrinter.MAX_DOCUMENT_BYTES

    /** The first eight bytes: "DSAPDOC1". */
    private val MAGIC = "DSAPDOC1".toByteArray(Charsets.US_ASCII)

    /** What the window manager answers once it filed the document's memory. */
    const val FILED: Byte = 1

    /** Writes the header at the start of [whole]: the magic, the document's [id] and the memory's [length]. */
    fun writeHeader(whole: ByteBuffer, id: Long, length: Long) {
        val header = whole.duplicate().order(ByteOrder.LITTLE_ENDIAN)
        header.position(0)
        header.put(MAGIC)
        header.putLong(id)
        header.putLong(length)
    }

    /** What the agent says on the connection: the document's [id] in eight bytes, lowest first. */
    fun naming(id: Long): ByteArray = ByteBuffer.allocate(8).order(ByteOrder.LITTLE_ENDIAN).putLong(id).array()

    /** Where the document goes in [whole], the memory's mapping: past the header. */
    fun room(whole: ByteBuffer): ByteBuffer {
        val room = whole.duplicate()
        room.position(SLOTS_START.toInt())
        return room.slice()
    }
}
