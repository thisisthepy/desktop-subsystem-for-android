package io.github.thisisthepy.dsa.agent.platform

import io.github.thisisthepy.dsa.agent.memory.AppMemoryPort
import io.github.thisisthepy.dsa.agent.memory.TrimLevel

/**
 * Sends the trims through the activity manager's dsa-hidden-trim shell command, which DSA's
 * framework adds: `cmd activity dsa-hidden-trim <process> <HIDDEN|BACKGROUND>`. It needs the
 * MANAGE_ACTIVITY_TASKS permission the agent holds. An app's main process has its package's name.
 */
class AndroidAppMemory : AppMemoryPort {
    override fun trim(packageName: String, level: TrimLevel) {
        serviceShell(ACTIVITY_SERVICE, HIDDEN_TRIM_COMMAND, packageName, level.name)
    }

    private companion object {
        // Context.ACTIVITY_SERVICE, the activity manager's binder.
        const val ACTIVITY_SERVICE = "activity"
        const val HIDDEN_TRIM_COMMAND = "dsa-hidden-trim"
    }
}
