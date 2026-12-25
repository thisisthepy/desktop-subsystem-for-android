package io.github.thisisthepy.dsa.agent.platform

import android.content.Context
import android.hardware.fingerprint.Fingerprint
import android.hardware.fingerprint.FingerprintEnrollOptions
import android.hardware.fingerprint.IFingerprintService
import android.hardware.fingerprint.IFingerprintServiceReceiver
import android.os.Binder
import android.os.ServiceManager
import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.lock.LockCalls
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit

/**
 * User 0's lock, through the framework's LockPatternUtils, which calls LockSettingsService.
 * The agent holds ACCESS_KEYGUARD_SECURE_STORAGE, a permission of the platform's signature,
 * and is the only caller the image's LockSettingsService lets change the lock.
 *
 * LockPatternUtils and LockscreenCredential are not in the SDK, so they are reached by
 * reflection, which a platform app may do; their methods used here are the same in Android 16
 * and 17. Checking the right credential is what unlocks the user's credential encrypted
 * storage (LockSettingsService unlocks the user once a credential matched).
 */
class AndroidLockSettings(private val context: Context, private val log: Log) : LockCalls {
    private val utils: Any? = try {
        Class.forName(UTILS).getConstructor(Context::class.java).newInstance(context)
    } catch (e: ReflectiveOperationException) {
        log.warn("this framework has no lock settings the agent can use; Android's lock is left as it is", e)
        null
    }
    private val credentialType: Class<*>? = try {
        Class.forName(CREDENTIAL)
    } catch (e: ClassNotFoundException) {
        null
    }

    private fun password(credential: ByteArray): Any =
        credentialType!!.getMethod("createPassword", CharSequence::class.java)
            .invoke(null, LockCalls.passwordOf(credential))!!

    private fun none(): Any = credentialType!!.getMethod("createNone").invoke(null)!!

    private fun <T> calling(what: String, fallback: T, call: (Any) -> T): T {
        val utils = utils ?: return fallback
        if (credentialType == null) return fallback
        return try {
            call(utils)
        } catch (e: ReflectiveOperationException) {
            log.warn("could not $what", (e as? java.lang.reflect.InvocationTargetException)?.targetException ?: e)
            fallback
        } catch (e: RuntimeException) {
            log.warn("could not $what", e)
            fallback
        }
    }

    override fun hasLock(): Boolean = calling("read Android's lock", false) { utils ->
        utils.javaClass.getMethod("isSecure", Int::class.javaPrimitiveType).invoke(utils, USER) as Boolean
    }

    override fun set(credential: ByteArray): Boolean = calling("set Android's lock", false) { utils ->
        setLock(utils, password(credential), none())
    }

    override fun clear(credential: ByteArray): Boolean = calling("remove Android's lock", false) { utils ->
        setLock(utils, none(), password(credential))
    }

    private fun setLock(utils: Any, new: Any, saved: Any): Boolean =
        utils.javaClass.getMethod("setLockCredential", credentialType, credentialType, Int::class.javaPrimitiveType)
            .invoke(utils, new, saved, USER) as Boolean

    private fun verify(utils: Any, credential: ByteArray, flags: Int): Any? =
        utils.javaClass.getMethod("verifyCredential", credentialType, Int::class.javaPrimitiveType, Int::class.javaPrimitiveType)
            .invoke(utils, password(credential), USER, flags)

    private fun matched(response: Any?): Boolean =
        response != null && response.javaClass.getMethod("isMatched").invoke(response) as Boolean

    override fun unlock(credential: ByteArray): Boolean = calling("open Android's lock", false) { utils ->
        matched(verify(utils, credential, 0))
    }

    override fun attest(credential: ByteArray, operationId: Long): ByteArray? =
        calling("prove the user's check to Android", null) { utils ->
            val response = verify(utils, credential, VERIFY_FLAG_REQUEST_GK_PW_HANDLE)
            if (!matched(response)) return@calling null
            val handle = response!!.javaClass.getMethod("getGatekeeperPasswordHandle").invoke(response) as Long
            try {
                val token = utils.javaClass.getMethod(
                    "verifyGatekeeperPasswordHandle",
                    Long::class.javaPrimitiveType,
                    Long::class.javaPrimitiveType,
                    Int::class.javaPrimitiveType,
                ).invoke(utils, handle, operationId, USER)
                if (!matched(token)) {
                    null
                } else {
                    token!!.javaClass.getMethod("getGatekeeperHAT").invoke(token) as ByteArray?
                }
            } finally {
                utils.javaClass.getMethod("removeGatekeeperPasswordHandle", Long::class.javaPrimitiveType)
                    .invoke(utils, handle)
            }
        }

    /**
     * Enrols the guest fingerprint sensor's one finger through the fingerprint service, as
     * Settings' enrolment does: a challenge from the sensor, the Gatekeeper token for it from
     * the host's credential, then the enrolment, which the HAL completes at once (its finger is
     * the host's owner check, not a touch). Each step waits for the service's own callback.
     */
    override fun enrollFinger(credential: ByteArray): Boolean {
        val service = ServiceManager.getService(FINGERPRINT_SERVICE)?.let { IFingerprintService.Stub.asInterface(it) }
            ?: return true // No fingerprint sensor: nothing to enrol.
        val packageName = context.opPackageName
        return try {
            val sensorId = service.getSensorPropertiesInternal(packageName).firstOrNull()?.sensorId ?: return true
            if (service.hasEnrolledFingerprints(sensorId, USER, packageName)) return true
            val token = Binder()
            val challenge = CompletableFuture<Long>()
            val enrolled = CompletableFuture<Boolean>()
            val receiver = Receiver(challenge, enrolled)
            service.generateChallenge(token, sensorId, USER, receiver, packageName)
            val value = challenge.get(CALLBACK_WAIT_SECONDS, TimeUnit.SECONDS)
            try {
                val hat = attest(credential, value) ?: return false
                try {
                    service.enroll(token, hat, USER, receiver, packageName, ENROLL_ENROLL, FingerprintEnrollOptions.Builder().build())
                } finally {
                    hat.fill(0)
                }
                enrolled.get(CALLBACK_WAIT_SECONDS, TimeUnit.SECONDS)
            } finally {
                service.revokeChallenge(token, sensorId, USER, packageName, value)
            }
        } catch (e: Exception) {
            log.warn("could not give the guest's fingerprint sensor its finger", e)
            false
        }
    }

    /** The fingerprint service's answers to the enrolment's steps. */
    private class Receiver(
        private val challenge: CompletableFuture<Long>,
        private val enrolled: CompletableFuture<Boolean>,
    ) : IFingerprintServiceReceiver.Stub() {
        override fun onChallengeGenerated(sensorId: Int, userId: Int, challenge: Long) {
            this.challenge.complete(challenge)
        }

        override fun onEnrollResult(fp: Fingerprint?, remaining: Int) {
            if (remaining == 0) enrolled.complete(true)
        }

        override fun onError(error: Int, vendorCode: Int) {
            challenge.completeExceptionally(IllegalStateException("the fingerprint service refused (error $error)"))
            enrolled.complete(false)
        }

        override fun onAcquired(acquiredInfo: Int, vendorCode: Int) {}
        override fun onAuthenticationSucceeded(fp: Fingerprint?, userId: Int, isStrongBiometric: Boolean) {}
        override fun onFingerprintDetected(sensorId: Int, userId: Int, isStrongBiometric: Boolean) {}
        override fun onAuthenticationFailed() {}
        override fun onRemoved(fp: Fingerprint?, remaining: Int) {}
        override fun onUdfpsPointerDown(sensorId: Int) {}
        override fun onUdfpsPointerUp(sensorId: Int) {}
        override fun onUdfpsOverlayShown() {}
    }

    private companion object {
        const val UTILS = "com.android.internal.widget.LockPatternUtils"
        const val CREDENTIAL = "com.android.internal.widget.LockscreenCredential"

        /** LockPatternUtils.VERIFY_FLAG_REQUEST_GK_PW_HANDLE. */
        const val VERIFY_FLAG_REQUEST_GK_PW_HANDLE = 1 shl 0
        const val USER = 0

        /** Context.FINGERPRINT_SERVICE. */
        const val FINGERPRINT_SERVICE = "fingerprint"

        /** FingerprintManager.ENROLL_ENROLL. */
        const val ENROLL_ENROLL = 2

        /** How long the fingerprint service has to call back; it answers within moments. */
        const val CALLBACK_WAIT_SECONDS = 10L
    }
}
