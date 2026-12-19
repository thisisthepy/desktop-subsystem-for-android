package io.github.thisisthepy.dsa.agent.lock

import com.google.protobuf.ByteString
import io.github.thisisthepy.dsa.agent.RecordingLog
import io.github.thisisthepy.dsa.agent.channel.HostCalls
import io.github.thisisthepy.dsa.control.v1.Envelope
import io.github.thisisthepy.dsa.control.v1.HostLock as HostLockMessage
import io.github.thisisthepy.dsa.control.v1.UserAuthKind
import io.github.thisisthepy.dsa.control.v1.UserAuthRequest
import io.github.thisisthepy.dsa.control.v1.UserAuthResult
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class HostLockTest {
    private val log = RecordingLog()
    private val hostCredential = ByteArray(32) { it.toByte() }

    /** Android's lock settings, faked: one password, which only the right one opens. */
    private class FakeLock(var password: String? = null) : LockCalls {
        var storageOpen = password == null
        val tokens = mutableListOf<Long>()
        var finger = false

        override fun hasLock() = password != null

        override fun set(credential: ByteArray): Boolean {
            if (password != null) return false
            password = LockCalls.passwordOf(credential)
            return true
        }

        override fun clear(credential: ByteArray): Boolean {
            if (password != LockCalls.passwordOf(credential)) return false
            password = null
            return true
        }

        override fun unlock(credential: ByteArray): Boolean {
            val right = password == LockCalls.passwordOf(credential)
            if (right) storageOpen = true
            return right
        }

        override fun attest(credential: ByteArray, operationId: Long): ByteArray? {
            if (password != LockCalls.passwordOf(credential)) return null
            tokens += operationId
            return byteArrayOf(0x48, 0x41, 0x54)
        }

        override fun enrollFinger(credential: ByteArray): Boolean {
            if (password != LockCalls.passwordOf(credential)) return false
            finger = true
            return true
        }
    }

    private var secured = true
    private var approved = true
    private val asked = mutableListOf<UserAuthRequest>()
    private lateinit var calls: HostCalls

    /** The host, faked: it answers the lock and the user checks at once. */
    private fun hostLock(lock: LockCalls): HostLock {
        calls = HostCalls({ frame ->
            val envelope = Envelope.parseFrom(frame)
            val answer = when {
                envelope.hasHostLockRequest() -> Envelope.newBuilder().setHostLock(
                    HostLockMessage.newBuilder()
                        .setRequestId(envelope.hostLockRequest.requestId)
                        .setSecured(secured)
                        .setCredential(ByteString.copyFrom(hostCredential)),
                ).build()
                envelope.hasUserAuthRequest() -> {
                    asked += envelope.userAuthRequest
                    Envelope.newBuilder().setUserAuthResult(
                        UserAuthResult.newBuilder()
                            .setRequestId(envelope.userAuthRequest.requestId)
                            .setApproved(approved)
                            .setReason(if (approved) "" else "the check was dismissed"),
                    ).build()
                }
                else -> return@HostCalls false
            }
            calls.handle(answer)
            true
        }, log)
        return HostLock(calls, lock, log, waitMillis = 1000, confirmWaitMillis = 1000)
    }

    @Test
    fun fr36_ce_storage_unlocks_at_boot_with_the_hosts_credential() {
        // The host has a lock and Android none: Android's lock is set with the host's
        // credential, so apps see a secured device.
        val lock = FakeLock()
        assertEquals(LockOutcome.SET, hostLock(lock).follow())
        assertEquals(LockCalls.passwordOf(hostCredential), lock.password)

        // The next boot: the storage is locked until the credential opens it, with no screen.
        lock.storageOpen = false
        assertEquals(LockOutcome.UNLOCKED, hostLock(lock).follow())
        assertTrue(lock.storageOpen)

        // The host's sign-in lock is gone: the lock DSA set is removed.
        secured = false
        assertEquals(LockOutcome.CLEARED, hostLock(lock).follow())
        assertFalse(lock.hasLock())

        // Neither has a lock: nothing changes.
        assertEquals(LockOutcome.NONE, hostLock(lock).follow())
        assertFalse(lock.hasLock())
    }

    @Test
    fun fr36_a_lock_set_inside_android_is_left_and_the_way_back_is_logged() {
        val lock = FakeLock(password = "1234")
        assertEquals(LockOutcome.NOT_OURS, hostLock(lock).follow())
        assertEquals("1234", lock.password)
        assertFalse(lock.storageOpen)
        assertTrue(log.lines.any { "reset Android's data" in it })
        // Not removed either when the host has no lock: the agent cannot open it.
        secured = false
        assertEquals(LockOutcome.NOT_OURS, hostLock(lock).follow())
        assertEquals("1234", lock.password)
    }

    @Test
    fun fr36_the_auth_dialog_reaches_the_host_and_answers_biometric_service() {
        val lock = FakeLock(password = LockCalls.passwordOf(hostCredential))
        val host = hostLock(lock)
        val request = HostLock.Confirmation(
            packageName = "com.mercadopago.wallet",
            uid = 10_123,
            title = "Unlock Mercado Pago",
            description = "",
            operationId = 77L,
            biometric = false,
        )
        val yes = host.confirm(request)
        assertTrue(yes is HostLock.Confirmed.Yes)
        assertArrayEquals(byteArrayOf(0x48, 0x41, 0x54), (yes as HostLock.Confirmed.Yes).token)
        // The token is for the app's operation, which Keystore checks.
        assertEquals(listOf(77L), lock.tokens)
        val sent = asked.single()
        assertEquals("com.mercadopago.wallet", sent.getPackage())
        assertEquals(10_123, sent.uid)
        assertEquals("Unlock Mercado Pago", sent.title)
        assertEquals(UserAuthKind.USER_AUTH_KIND_CREDENTIAL, sent.kind)

        // The host's check refused: no token, and the reason.
        approved = false
        val no = host.confirm(request)
        assertTrue(no is HostLock.Confirmed.No)
        assertEquals("the check was dismissed", (no as HostLock.Confirmed.No).reason)
        assertEquals(listOf(77L), lock.tokens)
    }

    @Test
    fun fr36_a_secured_android_has_the_fingerprint_sensors_finger() {
        // Set, and at each boot after, the sensor's one finger is the host's sign-in.
        val lock = FakeLock()
        assertEquals(LockOutcome.SET, hostLock(lock).follow())
        assertTrue(lock.finger)
        lock.finger = false
        assertEquals(LockOutcome.UNLOCKED, hostLock(lock).follow())
        assertTrue(lock.finger)
    }

    @Test
    fun fr36_a_biometric_prompt_is_answered_by_the_hosts_fingerprint_touch() {
        val lock = FakeLock(password = LockCalls.passwordOf(hostCredential))
        val host = hostLock(lock)
        val request = HostLock.Confirmation(
            packageName = "com.example.bank",
            uid = 10_200,
            title = "Sign in",
            description = "",
            operationId = 9L,
            biometric = true,
        )
        // Approved, the host touches the guest's fingerprint sensor; the agent proves nothing
        // with the credential, since the fingerprint HAL's own token answers BiometricService.
        assertTrue(host.confirm(request) === HostLock.Confirmed.Touched)
        assertEquals(UserAuthKind.USER_AUTH_KIND_BIOMETRIC, asked.single().kind)
        assertTrue(lock.tokens.isEmpty())
        approved = false
        assertTrue(host.confirm(request) is HostLock.Confirmed.No)
    }
}
