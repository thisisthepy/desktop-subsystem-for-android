package io.github.thisisthepy.dsa.agent.lock

import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.channel.HostCalls
import io.github.thisisthepy.dsa.control.v1.Envelope
import io.github.thisisthepy.dsa.control.v1.HostLockRequest
import io.github.thisisthepy.dsa.control.v1.UserAuthKind
import io.github.thisisthepy.dsa.control.v1.UserAuthRequest

/**
 * Android's lock settings of user 0, as the agent uses them. A credential is the host's
 * random bytes; Android takes it as a password ([passwordOf]).
 */
interface LockCalls {
    /** Whether user 0 has a lock credential. */
    fun hasLock(): Boolean

    /** Sets [credential] as user 0's lock where it has none. True when Android took it. */
    fun set(credential: ByteArray): Boolean

    /** Removes user 0's lock, which [credential] opens. True when Android removed it. */
    fun clear(credential: ByteArray): Boolean

    /**
     * Checks [credential] against user 0's lock. When it is right, Android unlocks the user's
     * credential encrypted storage, as after a lock screen. True when it was right.
     */
    fun unlock(credential: ByteArray): Boolean

    /**
     * Checks [credential] and returns the Gatekeeper token that proves it for [operationId],
     * which Android's Keystore takes for keys bound to the user's authentication; null when
     * the credential was not right.
     */
    fun attest(credential: ByteArray, operationId: Long): ByteArray?

    /**
     * Gives user 0 the guest fingerprint sensor's one finger, proven with [credential], where
     * the sensor has none: the sensor's finger is the host's owner check, so an app's biometric
     * prompt reaches the host. True when the user has the finger now, or the guest has no
     * fingerprint sensor.
     */
    fun enrollFinger(credential: ByteArray): Boolean

    companion object {
        /** A framework the agent cannot reach: no lock, and nothing changes. */
        val NONE = object : LockCalls {
            override fun hasLock() = false
            override fun set(credential: ByteArray) = false
            override fun clear(credential: ByteArray) = false
            override fun unlock(credential: ByteArray) = false
            override fun attest(credential: ByteArray, operationId: Long): ByteArray? = null
            override fun enrollFinger(credential: ByteArray) = false
        }

        /** The password Android's lock is set with: the credential's bytes in hex. */
        fun passwordOf(credential: ByteArray): String =
            credential.joinToString("") { "%02x".format(it.toInt() and 0xff) }
    }
}

/** What the host said of the account's lock. */
class HostLockState(val secured: Boolean, val credential: ByteArray, val message: String)

/** What [HostLock.apply] did. */
enum class LockOutcome {
    /** Neither the host nor Android has a lock. */
    NONE,

    /** The host has a lock, and Android's was set with the host's credential. */
    SET,

    /** Android's lock was opened with the host's credential, so its storage is unlocked. */
    UNLOCKED,

    /** The host has no lock any more, and the lock DSA set was removed. */
    CLEARED,

    /** Android has a lock the host's credential does not open: one set inside Android. */
    NOT_OURS,

    /** The host gave no credential, or did not answer. */
    NO_CREDENTIAL,

    /** Android refused to set or remove the lock. */
    FAILED,
}

/**
 * Android's lock is the host's sign-in: the agent sets it, opens it at each boot, and removes
 * it, with the credential only the host keeps, and confirms the user for apps through the
 * host's own check.
 *
 * At each connection the agent asks the host ([HostLockRequest]) and [apply]s the answer:
 * - the host has a lock and Android none: Android's lock is set with the host's credential,
 *   so apps that need a secured device see one;
 * - Android has a lock: it is opened with the credential, which unlocks the user's credential
 *   encrypted storage without any screen in the guest, and is removed when the host has no
 *   lock any more;
 * - a lock the credential does not open was set inside Android before its lock became the
 *   host's. It is left as it is: resetting Android's data, or installing again, is the way
 *   back, and the log says so.
 *
 * An app that asks Android to confirm the user ([confirm]) is answered by the host's owner
 * check. For the device credential, once that passed, the agent checks the host's credential
 * with Android, which gives the Gatekeeper token Android's Keystore needs for keys bound to the
 * user's authentication. For a biometric, the host tells the guest's fingerprint HAL as well,
 * which answers the authentication BiometricService runs with a token of its own. The
 * credential is asked of the host each time and never kept by the agent.
 */
class HostLock(
    private val calls: HostCalls,
    private val lock: LockCalls,
    private val log: Log,
    private val waitMillis: Long = LOCK_WAIT_MILLIS,
    private val confirmWaitMillis: Long = CONFIRM_WAIT_MILLIS,
) {
    /** The host's answer now; null when it did not answer. */
    fun ask(): HostLockState? {
        val id = calls.nextId()
        val request = Envelope.newBuilder().setHostLockRequest(HostLockRequest.newBuilder().setRequestId(id)).build()
        val answer = calls.call(id, request, waitMillis)?.takeIf { it.hasHostLock() }?.hostLock ?: return null
        return HostLockState(answer.secured, answer.credential.toByteArray(), answer.message)
    }

    /** Asks the host and makes Android's lock follow its answer. */
    fun follow(): LockOutcome {
        // No framework to set a lock in (a test's agent): nothing to ask the host either.
        if (lock === LockCalls.NONE) return LockOutcome.NONE
        val state = ask()
        if (state == null) {
            log.warn("the host did not say whether it has a sign-in lock; Android's lock stays as it is")
            return LockOutcome.NO_CREDENTIAL
        }
        return apply(state)
    }

    /** Makes Android's lock follow [state]. */
    fun apply(state: HostLockState): LockOutcome {
        val credential = state.credential
        if (credential.isEmpty()) {
            log.warn("the host gave no lock credential: ${state.message.ifEmpty { "no reason given" }}")
            return LockOutcome.NO_CREDENTIAL
        }
        val outcome = try {
            val followed = if (lock.hasLock()) {
                when {
                    !lock.unlock(credential) -> {
                        log.warn(
                            "Android has a screen lock that was set inside Android, which the PC's sign-in does " +
                                "not open, so Android's storage stays locked; reset Android's data (dsa reset-data) " +
                                "or install again to make the PC's sign-in its lock",
                        )
                        LockOutcome.NOT_OURS
                    }
                    state.secured -> LockOutcome.UNLOCKED
                    lock.clear(credential) -> LockOutcome.CLEARED
                    else -> LockOutcome.FAILED
                }
            } else if (state.secured) {
                if (lock.set(credential)) LockOutcome.SET else LockOutcome.FAILED
            } else {
                LockOutcome.NONE
            }
            // A secured Android has the fingerprint sensor's finger too; removing the lock
            // removes it with the rest of the user's biometrics.
            if ((followed == LockOutcome.SET || followed == LockOutcome.UNLOCKED) && !lock.enrollFinger(credential)) {
                log.warn("the guest's fingerprint sensor has no finger for the PC's sign-in; biometric prompts cannot reach the host")
            }
            followed
        } finally {
            credential.fill(0)
        }
        log.info("Android's lock follows the PC's sign-in: ${outcome.name.lowercase()}")
        return outcome
    }

    /** What an app asked Android to confirm. */
    class Confirmation(
        val packageName: String,
        val uid: Int,
        val title: String,
        val description: String,
        val operationId: Long,
        val biometric: Boolean,
    )

    /** How a confirmation ended. */
    sealed class Confirmed {
        /** The user confirmed: [token] is the Gatekeeper token for the app's operation. */
        class Yes(val token: ByteArray) : Confirmed()

        /**
         * The user confirmed a biometric: the host told the guest's fingerprint sensor, whose
         * HAL answers BiometricService with its token.
         */
        object Touched : Confirmed()

        /** The user did not confirm, or it could not be checked; [reason] says why. */
        class No(val reason: String) : Confirmed()
    }

    /** Asks the host's owner check for [request], and proves it to Android when it passed. Blocks. */
    fun confirm(request: Confirmation): Confirmed {
        val id = calls.nextId()
        val message = UserAuthRequest.newBuilder()
            .setRequestId(id)
            .setPackage(request.packageName)
            .setUid(request.uid)
            .setTitle(request.title)
            .setDescription(request.description)
            .setKind(if (request.biometric) UserAuthKind.USER_AUTH_KIND_BIOMETRIC else UserAuthKind.USER_AUTH_KIND_CREDENTIAL)
        val answer = calls.call(id, Envelope.newBuilder().setUserAuthRequest(message).build(), confirmWaitMillis)
            ?.takeIf { it.hasUserAuthResult() }?.userAuthResult
            ?: return Confirmed.No("this computer did not answer")
        if (!answer.approved) return Confirmed.No(answer.reason.ifEmpty { "the check was not passed" })
        if (request.biometric) return Confirmed.Touched
        val state = ask() ?: return Confirmed.No("this computer did not give Android's lock credential")
        val credential = state.credential
        if (credential.isEmpty()) return Confirmed.No(state.message.ifEmpty { "this computer has no lock credential" })
        return try {
            lock.attest(credential, request.operationId)?.let { Confirmed.Yes(it) }
                ?: Confirmed.No("Android's lock is not the PC's sign-in")
        } finally {
            credential.fill(0)
        }
    }

    companion object {
        /** How long the host has to say how the lock is set. */
        const val LOCK_WAIT_MILLIS = 10_000L

        /**
         * How long the host's check has: longer than its prompt's longest time (a screen
         * reader's), so the host's own timeout ends it first.
         */
        const val CONFIRM_WAIT_MILLIS = 330_000L
    }
}
