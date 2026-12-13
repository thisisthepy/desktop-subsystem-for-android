package io.github.thisisthepy.dsa.agent.platform

import android.content.Context
import android.os.IBinder
import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.lock.HostLock

/**
 * One showAuthenticationDialog call of BiometricService: what the app's prompt says, the
 * app, the operation its token is for, and BiometricService's receiver of the answer.
 */
class AuthDialogRequest(
    val requestId: Long,
    val packageName: String,
    val userId: Int,
    val operationId: Long,
    val title: String,
    val description: String,
    val credentialAllowed: Boolean,
    val sensorIds: IntArray,
    val requireConfirmation: Boolean,
    val receiver: IBinder,
)

/** Where the status bar hands the authentication dialog's calls. */
interface AuthDialogCalls {
    fun show(request: AuthDialogRequest)

    fun hide(requestId: Long)

    /** BiometricService says the dialog's biometric was accepted (onBiometricAuthenticated). */
    fun authenticated()

    /** BiometricService says the dialog's biometric ended in an error (onBiometricError). */
    fun error(error: Int)
}

/**
 * The dialog SystemUI shows a phone for BiometricPrompt, the device credential and
 * KeyguardManager's confirm credential, which the guest has no SystemUI to show: the host's
 * own check (Windows Hello, Touch ID or the login password, polkit) stands in for it.
 *
 * BiometricService calls the status bar's showAuthenticationDialog and waits for its
 * receiver's onDialogDismissed. Each call is asked of the host on a thread of its own.
 *
 * - With a sensor (a biometric prompt; the guest's one sensor is DSA's fingerprint HAL), the
 *   dialog first tells BiometricService it is shown (onDialogAnimatedIn), which starts the
 *   sensor's authentication, then asks the host for a biometric. Once the host's check passed,
 *   the host touches the sensor itself (FingerprintTouch), the HAL answers BiometricService with
 *   its signed token, and BiometricService says so (onBiometricAuthenticated): only then is the
 *   dialog dismissed, as confirmed, or as needing no confirmation.
 * - Without one (the device credential), the dialog is answered with
 *   DISMISSED_REASON_CREDENTIAL_CONFIRMED and the Gatekeeper token of the app's operation once
 *   the host's check passed, which BiometricService hands to Keystore before it tells the app it
 *   succeeded.
 *
 * A check that did not pass is answered with DISMISSED_REASON_USER_CANCEL, and a sensor error
 * with DISMISSED_REASON_ERROR. A dialog BiometricService took back (hideAuthenticationDialog)
 * gets no answer: the session it belonged to has ended.
 */
class AndroidAuthDialogs(
    private val context: Context,
    private val log: Log,
    private val lock: () -> HostLock?,
) : AuthDialogCalls {
    private val hidden = java.util.Collections.newSetFromMap(java.util.concurrent.ConcurrentHashMap<Long, Boolean>())
    private val answered = java.util.Collections.newSetFromMap(java.util.concurrent.ConcurrentHashMap<Long, Boolean>())

    /** The dialog shown now: BiometricService shows one at a time. */
    @Volatile
    private var current: AuthDialogRequest? = null

    override fun show(request: AuthDialogRequest) {
        current = request
        Thread({ answer(request) }, "dsa-user-check").start()
    }

    override fun hide(requestId: Long) {
        hidden += requestId
    }

    override fun authenticated() {
        val request = current ?: return
        val reason = if (request.requireConfirmation) {
            reason("DISMISSED_REASON_BIOMETRIC_CONFIRMED", BIOMETRIC_CONFIRMED)
        } else {
            reason("DISMISSED_REASON_BIOMETRIC_CONFIRM_NOT_REQUIRED", BIOMETRIC_CONFIRM_NOT_REQUIRED)
        }
        dismiss(request, reason, null)
    }

    override fun error(error: Int) {
        val request = current ?: return
        log.info("${request.packageName}'s biometric check ended with the sensor's error $error")
        dismiss(request, reason("DISMISSED_REASON_ERROR", ERROR), null)
    }

    private fun answer(request: AuthDialogRequest) {
        if (request.sensorIds.isNotEmpty()) {
            answerBiometric(request)
            return
        }
        val confirmed = lock()?.confirm(confirmation(request, biometric = false))
            ?: HostLock.Confirmed.No("the agent is not connected to the host")
        val (reason, token) = when (confirmed) {
            is HostLock.Confirmed.Yes -> reason("DISMISSED_REASON_CREDENTIAL_CONFIRMED", CREDENTIAL_CONFIRMED) to confirmed.token
            is HostLock.Confirmed.Touched -> return // Not asked for a biometric; nothing to prove.
            is HostLock.Confirmed.No -> {
                log.info("${request.packageName}'s check of the user ended without it: ${confirmed.reason}")
                reason("DISMISSED_REASON_USER_CANCEL", USER_CANCEL) to null
            }
        }
        dismiss(request, reason, token)
    }

    private fun answerBiometric(request: AuthDialogRequest) {
        // Shown: BiometricService starts the sensor's authentication, which waits for the host.
        if (!callReceiver(request, "onDialogAnimatedIn", arrayOf(Boolean::class.javaPrimitiveType!!), arrayOf(true))) {
            dismiss(request, reason("DISMISSED_REASON_ERROR", ERROR), null)
            return
        }
        val confirmed = lock()?.confirm(confirmation(request, biometric = true))
            ?: HostLock.Confirmed.No("the agent is not connected to the host")
        if (confirmed is HostLock.Confirmed.No) {
            log.info("${request.packageName}'s biometric check of the user ended without it: ${confirmed.reason}")
            dismiss(request, reason("DISMISSED_REASON_USER_CANCEL", USER_CANCEL), null)
        }
        // Touched: BiometricService hears the sensor and calls authenticated().
    }

    /** Answers [request]'s receiver once, unless BiometricService took the dialog back. */
    private fun dismiss(request: AuthDialogRequest, reason: Int, token: ByteArray?) {
        try {
            if (hidden.remove(request.requestId) || !answered.add(request.requestId)) return
            if (current === request) current = null
            callReceiver(
                request,
                "onDialogDismissed",
                arrayOf(Int::class.javaPrimitiveType!!, ByteArray::class.java),
                arrayOf(reason, token),
            )
        } finally {
            token?.fill(0)
        }
    }

    private fun callReceiver(request: AuthDialogRequest, method: String, types: Array<Class<*>>, args: Array<Any?>): Boolean =
        try {
            val receiver = Class.forName("$RECEIVER\$Stub")
                .getMethod("asInterface", IBinder::class.java)
                .invoke(null, request.receiver)
            Class.forName(RECEIVER).getMethod(method, *types).invoke(receiver, *args)
            true
        } catch (e: ReflectiveOperationException) {
            log.warn("could not tell Android about ${request.packageName}'s check of the user ($method)", e)
            false
        }

    private fun confirmation(request: AuthDialogRequest, biometric: Boolean): HostLock.Confirmation {
        val uid = try {
            context.packageManager.getPackageUid(request.packageName, 0)
        } catch (e: Exception) {
            0
        }
        return HostLock.Confirmation(
            packageName = request.packageName,
            uid = uid,
            title = request.title,
            description = request.description,
            operationId = request.operationId,
            biometric = biometric,
        )
    }

    /** BiometricPrompt's hidden dismissal reason [name], as this framework numbers it. */
    private fun reason(name: String, fallback: Int): Int = try {
        android.hardware.biometrics.BiometricPrompt::class.java.getField(name).getInt(null)
    } catch (e: ReflectiveOperationException) {
        fallback
    }

    private companion object {
        const val RECEIVER = "android.hardware.biometrics.IBiometricSysuiReceiver"
        const val BIOMETRIC_CONFIRMED = 1
        const val USER_CANCEL = 3
        const val BIOMETRIC_CONFIRM_NOT_REQUIRED = 4
        const val ERROR = 5
        const val CREDENTIAL_CONFIRMED = 7
    }
}
