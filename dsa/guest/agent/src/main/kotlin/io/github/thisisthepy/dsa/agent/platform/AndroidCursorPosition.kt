package io.github.thisisthepy.dsa.agent.platform

import android.graphics.PointF
import android.view.Display
import io.github.thisisthepy.dsa.agent.input.CursorPosition
import java.lang.reflect.InvocationTargetException
import java.lang.reflect.Method

/**
 * Where the framework's mouse pointer is on the default display, from the input manager
 * service's getCursorPositionInLogicalDisplay: the place the guest's mouse moves from. The call
 * is not in the SDK and is made by reflection, through InputManagerGlobal; it needs
 * INJECT_EVENTS, which the agent holds as a platform app. The agent asks only when the control
 * daemon does not know the place (it or the agent started again, or pointer capture ended) and
 * when the display changes.
 */
class AndroidCursorPosition : CursorPosition {
    private val service: Any by lazy {
        val global = Class.forName("android.hardware.input.InputManagerGlobal")
            .getMethod("getInstance")
            .invoke(null) ?: error("the input manager is not up")
        global.javaClass.getMethod("getInputManagerService").invoke(global)
            ?: error("the input manager service is not up")
    }

    private val getCursorPosition: Method by lazy {
        Class.forName("android.hardware.input.IInputManager")
            .getMethod("getCursorPositionInLogicalDisplay", Int::class.javaPrimitiveType)
    }

    override fun read(): Pair<Float, Float>? {
        val point = try {
            getCursorPosition.invoke(service, Display.DEFAULT_DISPLAY) as PointF?
        } catch (e: InvocationTargetException) {
            throw (e.cause as? RuntimeException) ?: IllegalStateException(e.cause)
        }
        return point?.let { it.x to it.y }
    }
}
