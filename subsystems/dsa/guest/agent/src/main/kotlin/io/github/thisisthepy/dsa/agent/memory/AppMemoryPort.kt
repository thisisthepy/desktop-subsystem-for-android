package io.github.thisisthepy.dsa.agent.memory

/** The memory trims the framework sends an app that goes to the background. */
enum class TrimLevel {
    /** TRIM_MEMORY_UI_HIDDEN: the app's UI is not seen. */
    HIDDEN,

    /** TRIM_MEMORY_BACKGROUND: the app has been in the background for a while. */
    BACKGROUND,
}

/** Sends an app a memory trim although Android shows its task ([HiddenApps]). */
fun interface AppMemoryPort {
    /** Sends the main process of [packageName] the trim [level]. Throws with the reason when it is not sent. */
    fun trim(packageName: String, level: TrimLevel)

    companion object {
        val NONE = AppMemoryPort { _, _ -> }
    }
}
