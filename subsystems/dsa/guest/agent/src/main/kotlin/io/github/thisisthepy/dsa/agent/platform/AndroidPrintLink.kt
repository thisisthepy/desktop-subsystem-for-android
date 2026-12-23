package io.github.thisisthepy.dsa.agent.platform

import android.os.Looper
import android.os.MessageQueue
import android.os.ParcelFileDescriptor
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.util.Log
import io.github.thisisthepy.dsa.agent.print.DocumentMemory
import io.github.thisisthepy.dsa.agent.print.LinkDocument
import java.io.File
import java.io.FileDescriptor
import java.nio.ByteBuffer

/**
 * The memory of one print document made through the host's `print` link, where the guest's
 * kernel is a program of the host (`/dev/host-print`).
 *
 * The document's memory is the memory of a connection of its own: the agent opens the link, maps
 * the connection's memory ([LinkDocument.BYTES], room for the largest document) before it sends
 * anything, so the kernel gives the pages to the window manager, and names the document. The
 * app's bytes are read straight into those pages, so the document is written once, into memory
 * the window manager has already, and nothing of it crosses the control channel. The kernel
 * commits each piece of that memory when it is first touched, so the document costs only what the
 * app wrote.
 *
 * Once the app wrote the whole document, [whenFiled] waits for the window manager to have filed
 * it, through the main looper's file descriptor events, so no thread waits. The connection stays
 * open until the window manager ends it, which it does once its dialog let go of the document, or
 * until the agent [release]s the memory (a newer layout replaced the document, or the job ended);
 * either way the memory is unmapped and the connection closed.
 */
class AndroidPrintLink(private val id: Long) : DocumentMemory {
    private class Mapped(val socket: ParcelFileDescriptor, val address: Long, val room: ByteBuffer)

    private var mapped: Mapped? = null
    private var refused = false
    private var closed = false
    private var waiting: ((Boolean) -> Unit)? = null

    @Synchronized
    override fun room(): ByteBuffer? {
        mapped?.let { return it.room.takeIf { room -> room.hasRemaining() } }
        if (refused || closed) return null
        val made = try {
            open()
        } catch (e: Exception) {
            refuse("the document's memory could not be made: ${e.message}")
            refused = true
            return null
        }
        mapped = made
        return made.room
    }

    /** Opens the connection, maps its memory, writes the header and names the document on it. */
    private fun open(): Mapped {
        val bytes = LinkDocument.BYTES
        val socket = connect()
        try {
            val address = Os.mmap(0, bytes, OsConstants.PROT_READ or OsConstants.PROT_WRITE, OsConstants.MAP_SHARED, socket.fileDescriptor, 0)
            val whole = try {
                directBuffer(address, bytes.toInt())
            } catch (e: Exception) {
                Os.munmap(address, bytes)
                throw e
            }
            LinkDocument.writeHeader(whole, id, bytes)
            val naming = LinkDocument.naming(id)
            var written = 0
            while (written < naming.size) written += Os.write(socket.fileDescriptor, naming, written, naming.size - written)
            return Mapped(socket, address, LinkDocument.room(whole))
        } catch (e: Exception) {
            socket.close()
            throw e
        }
    }

    @Synchronized
    override fun copy(size: Long): ByteArray {
        val written = mapped?.room?.duplicate() ?: return ByteArray(0)
        written.flip()
        val out = ByteArray(minOf(size, written.remaining().toLong()).toInt())
        written.get(out)
        return out
    }

    /**
     * Calls [done] on the main thread once the window manager filed the document (`true`), or once
     * the connection ended or answered otherwise first (`false`). The main thread is not held: the
     * connection is looked at when the looper says it has something to read.
     */
    fun whenFiled(done: (Boolean) -> Unit) {
        val socket = synchronized(this) {
            // Closed already: whoever closed it answered the layout.
            if (closed) return
            mapped?.socket?.also { waiting = done }
        }
        if (socket == null) {
            done(false)
            return
        }
        Looper.getMainLooper().queue.addOnFileDescriptorEventListener(socket.fileDescriptor, EVENTS, Listener())
    }

    /** Hears the connection: the window manager's answer, then the end of the connection. */
    private inner class Listener : MessageQueue.OnFileDescriptorEventListener {
        private var answered = false

        override fun onFileDescriptorEvents(fd: FileDescriptor, events: Int): Int {
            val said = ByteArray(1)
            val read = try {
                Os.read(fd, said, 0, 1)
            } catch (e: ErrnoException) {
                if (e.errno == OsConstants.EINTR || e.errno == OsConstants.EAGAIN) return EVENTS
                0
            }
            if (read == 1 && !answered && said[0] == LinkDocument.FILED) {
                answered = true
                tell(true)
                return EVENTS
            }
            // The window manager ended the connection: it let go of the document, or never took
            // it. Either way the memory goes now.
            tell(false)
            close()
            return 0
        }
    }

    /** Gives [whenFiled]'s answer once. */
    private fun tell(filed: Boolean) {
        val done = synchronized(this) {
            val done = waiting
            waiting = null
            done
        }
        done?.invoke(filed)
    }

    override fun release() {
        // On the main thread, where the connection is listened to.
        if (Looper.myLooper() == Looper.getMainLooper()) close() else android.os.Handler(Looper.getMainLooper()).post { close() }
    }

    /**
     * Unmaps the memory and closes the connection, once. A [whenFiled] still waiting is not
     * answered: whoever closes the memory before the window manager filed it answers the layout.
     */
    fun close() {
        val gone = synchronized(this) {
            if (closed) return
            closed = true
            waiting = null
            mapped
        } ?: return
        Looper.getMainLooper().queue.removeOnFileDescriptorEventListener(gone.socket.fileDescriptor)
        try {
            Os.munmap(gone.address, LinkDocument.BYTES)
        } catch (e: ErrnoException) {
            Log.w(TAG, "a print document's memory could not be unmapped: ${e.message}")
        }
        gone.socket.close()
    }

    private fun refuse(why: String) {
        if (said == why) return
        said = why
        Log.w(TAG, "a print document goes in pieces: $why")
    }

    companion object {
        private const val TAG = "dsa-agent"
        private const val DEVICE = "/dev/host-print"

        /** `HOSTED_LINK_CONNECT` of the hosted kernel's `asm/hosted_link.h`: `_IO('H', 0xd0)`. */
        private const val HOSTED_LINK_CONNECT = 0x48d0

        /** The connection has something to read, or it ended. */
        private const val EVENTS = MessageQueue.OnFileDescriptorEventListener.EVENT_INPUT or
            MessageQueue.OnFileDescriptorEventListener.EVENT_ERROR

        /** The last reason a document went in pieces, said once until it changes. */
        @Volatile
        private var said: String? = null

        /** Whether the guest's kernel has the host's `print` link: it is a program of the host, and the window manager serves it. */
        fun available(): Boolean = File(DEVICE).exists()

        /** A connection to the window manager's `print` program. */
        private fun connect(): ParcelFileDescriptor {
            val device = Os.open(DEVICE, OsConstants.O_RDWR or OsConstants.O_CLOEXEC, 0)
            try {
                return ParcelFileDescriptor.adoptFd(ioctl(device, HOSTED_LINK_CONNECT))
            } finally {
                Os.close(device)
            }
        }

        /**
         * `ioctl(fd, command)`, whose result is a new descriptor. `Os.ioctlInt` is the platform's
         * own and not in the SDK; the agent, a platform app, may call it. Its signature changed
         * between releases: a third argument the kernel ignores for this command.
         */
        private fun ioctl(fd: FileDescriptor, command: Int): Int {
            val os = Os::class.java
            val call = try {
                val method = os.getMethod("ioctlInt", FileDescriptor::class.java, Int::class.javaPrimitiveType)
                ({ method.invoke(null, fd, command) as Int })
            } catch (e: NoSuchMethodException) {
                val ref = Class.forName("android.system.Int32Ref")
                val method = os.getMethod("ioctlInt", FileDescriptor::class.java, Int::class.javaPrimitiveType, ref)
                val value = ref.getConstructor(Int::class.javaPrimitiveType).newInstance(0)
                ({ method.invoke(null, fd, command, value) as Int })
            }
            try {
                return call()
            } catch (e: java.lang.reflect.InvocationTargetException) {
                throw e.targetException
            }
        }

        /** The memory at [address], [length] bytes long, as a buffer; the mapping stays the caller's. */
        private fun directBuffer(address: Long, length: Int): ByteBuffer {
            val constructor = Class.forName("java.nio.DirectByteBuffer")
                .getDeclaredConstructor(Long::class.javaPrimitiveType, Int::class.javaPrimitiveType)
            constructor.isAccessible = true
            return constructor.newInstance(address, length) as ByteBuffer
        }
    }
}
