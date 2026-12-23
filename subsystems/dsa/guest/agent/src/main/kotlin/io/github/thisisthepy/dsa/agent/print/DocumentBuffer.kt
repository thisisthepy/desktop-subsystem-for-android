package io.github.thisisthepy.dsa.agent.print

import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer

/**
 * Where the host said to write a layout's document: [length] bytes from [offset] of the memory
 * the host shares for print documents, whose header carries [regionId].
 */
data class DocumentSlot(val regionId: Long, val offset: Long, val length: Long)

/** A document the app wrote, as it goes to the host. */
sealed interface Pdf {
    /** Its bytes, which go to the host in pieces on the control channel. */
    class Bytes(val bytes: ByteArray) : Pdf

    /** It lies at the start of the layout's slot, [size] bytes; the host reads it there. */
    class InSlot(val size: Long) : Pdf
}

/**
 * Memory a layout's document is read into where the host reads it.
 *
 * The slot of the memory the host shares is one piece of room. So is the memory of a document's
 * own link ([io.github.thisisthepy.dsa.agent.platform.AndroidPrintLink]), with room for the
 * largest document, of which the kernel commits only what is written.
 */
interface DocumentMemory {
    /**
     * Room for the next bytes, which goes on where the bytes before ended, or `null` once there is
     * none: the document then goes to the host in pieces.
     */
    fun room(): ByteBuffer?

    /** The first [size] bytes, copied out once, when the document goes in pieces after all. */
    fun copy(size: Long): ByteArray

    /** Nothing more is written; the memory may go back. Called once, after the last read. */
    fun release() {}
}

/** A slot of the memory the host shares, as one piece of room. */
private class OneSlot(private val slot: ByteBuffer) : DocumentMemory {
    override fun room(): ByteBuffer? = slot.takeIf { it.hasRemaining() }

    override fun copy(size: Long): ByteArray {
        val written = slot.duplicate()
        written.flip()
        return ByteArray(written.remaining()).also { written.get(it) }
    }
}

/**
 * The bytes of one layout's document as the app writes them into its pipe.
 *
 * With [memory] (the agent's mapping of the slot the host named, or the memory of a link of
 * the document's own), each read from the pipe lands in that memory itself: the kernel copies the
 * app's bytes out of the pipe straight into the memory the host reads, so the document is written
 * once and no copy of it is kept or sent. Only a document larger than the memory can hold is
 * copied out of it, once, to go to the host in pieces instead. Without memory (an image without
 * the driver, a host that shares no memory for print documents) the document is gathered in
 * memory, as before.
 *
 * Reads and [revoke] take turns: once [revoke] returns, nothing more is written to the memory,
 * so the agent may give it back to the host.
 */
class DocumentBuffer private constructor(private val memory: DocumentMemory?, private val max: Long) {
    /** A document read into the slot [slot] of the memory the host shares, or gathered in memory without one. */
    constructor(slot: ByteBuffer?, max: Long) : this(slot?.let { OneSlot(it) }, max)

    /** What one read came to. */
    enum class Step { MORE, END, TOO_LARGE, REVOKED }

    private val lock = Any()
    private var revoked = false
    private var spilled: ByteArrayOutputStream? = if (memory == null) ByteArrayOutputStream() else null
    private var scratch: ByteArray? = null

    /** The bytes read so far. */
    var size = 0L
        private set

    /** Whether the bytes so far are all in the memory the host reads. */
    val inSlot: Boolean
        get() = synchronized(lock) { spilled == null }

    /**
     * Reads once with [read], which puts what the pipe holds into the buffer it is given and
     * returns how many bytes that was, or 0 or less once the app closed the pipe.
     */
    fun fill(read: (ByteBuffer) -> Int): Step = synchronized(lock) {
        if (revoked) return Step.REVOKED
        val room = if (spilled == null) memory?.room() else null
        if (room != null) {
            val got = read(room)
            if (got <= 0) return Step.END
            size += got
            return if (size > max) Step.TOO_LARGE else Step.MORE
        }
        val bytes = scratch ?: ByteArray(READ_BYTES).also { scratch = it }
        val got = read(ByteBuffer.wrap(bytes))
        if (got <= 0) return Step.END
        val out = spilled ?: spill()
        out.write(bytes, 0, got)
        size += got
        return if (size > max) Step.TOO_LARGE else Step.MORE
    }

    /** The memory is full and the app writes on: what it holds is copied out, once. */
    private fun spill(): ByteArrayOutputStream {
        val out = ByteArrayOutputStream()
        memory?.let { out.write(it.copy(size)) }
        spilled = out
        return out
    }

    /** Nothing more is written to the memory after this returns. */
    fun revoke() {
        val release = synchronized(lock) {
            val first = !revoked
            revoked = true
            first
        }
        if (release) memory?.release()
    }

    /** The document as it goes to the host. */
    fun result(): Pdf = synchronized(lock) {
        val out = spilled
        if (out == null) Pdf.InSlot(size) else Pdf.Bytes(out.toByteArray())
    }

    /** The document's bytes, copied out of the memory the host reads: for a host that could not take that memory. */
    fun copied(): Pdf.Bytes = synchronized(lock) {
        val out = spilled
        Pdf.Bytes(out?.toByteArray() ?: memory?.copy(size) ?: ByteArray(0))
    }

    companion object {
        /** How much one read takes when the document is gathered in memory. */
        const val READ_BYTES = 64 * 1024

        /** A document read into [memory]. */
        fun into(memory: DocumentMemory, max: Long) = DocumentBuffer(memory, max)
    }
}
