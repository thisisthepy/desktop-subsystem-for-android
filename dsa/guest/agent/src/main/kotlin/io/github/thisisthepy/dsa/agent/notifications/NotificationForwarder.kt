package io.github.thisisthepy.dsa.agent.notifications

import com.google.protobuf.ByteString
import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.control.v1.Envelope
import io.github.thisisthepy.dsa.control.v1.GuestNotification
import io.github.thisisthepy.dsa.control.v1.NotificationButton
import io.github.thisisthepy.dsa.control.v1.NotificationRemoved

/** One action button of a notification (Notification.Action), as the agent reads it. */
data class NoticeAction(
    val title: String,
    /** Whether it takes a reply: it has a RemoteInput that takes text or offers choices. */
    val reply: Boolean = false,
    /** The RemoteInput's label, which the reply field shows while it is empty. */
    val replyLabel: String = "",
    /** The replies the RemoteInput offers to pick from. */
    val replyChoices: List<String> = emptyList(),
    /** True when the RemoteInput takes only one of [replyChoices]. */
    val replyChoicesOnly: Boolean = false,
    /** Notification.Action.getSemanticAction(): 0 none, 1 reply, 2 mark as read, ... */
    val semanticAction: Int = 0,
)

/** One message of a conversation (Notification.MessagingStyle.Message), as the agent reads it. */
data class NoticeMessage(val sender: String, val text: String)

/**
 * What the shade shows of a notification once it is expanded, as the host's notification
 * centre shows it: a conversation's latest messages with their senders, an inbox's lines, the
 * big text, else the text.
 */
object NoticeText {
    /** The most lines of a conversation or an inbox the host is sent: a toast shows a few. */
    const val MAX_LINES = 6

    fun compose(text: String, bigText: String, lines: List<String>, messages: List<NoticeMessage>): String = when {
        messages.isNotEmpty() -> messages.takeLast(MAX_LINES).joinToString("\n") { message ->
            if (message.sender.isBlank()) message.text else "${message.sender}: ${message.text}"
        }
        lines.isNotEmpty() -> lines.take(MAX_LINES).joinToString("\n")
        bigText.isNotBlank() -> bigText
        else -> text
    }
}

/** The parts of a notification beyond its words and buttons, as the agent reads them. */
class NoticeStyle(
    /** Notification.EXTRA_PROGRESS of EXTRA_PROGRESS_MAX; a max of 0 is no progress. */
    val progress: Int = 0,
    val progressMax: Int = 0,
    val progressIndeterminate: Boolean = false,
    /** The app's own icon drawn from its adaptive icon, a PNG image; empty for none. */
    val appIconPng: ByteArray = ByteArray(0),
    /** Notification.EXTRA_SUB_TEXT. */
    val subText: String = "",
    /** FLAG_ONLY_ALERT_ONCE. */
    val alertOnce: Boolean = false,
    /** Notification.getGroup(), and the title of its summary or conversation. */
    val group: String = "",
    val groupTitle: String = "",
    /** A BigPictureStyle's picture, a JPEG image; empty for none. */
    val pictureJpeg: ByteArray = ByteArray(0),
    /** The large icon is a person's picture (a conversation's latest sender). */
    val iconIsPerson: Boolean = false,
    /** Do Not Disturb holds it back (Ranking.matchesInterruptionFilter() is false). */
    val silenced: Boolean = false,
    /** Notification.category. */
    val category: String = "",
) {
    /** Whether it shows progress: a bar with a maximum, or one with no known end. */
    val showsProgress: Boolean get() = progressIndeterminate || progressMax > 0

    override fun equals(other: Any?): Boolean =
        other is NoticeStyle && progress == other.progress && progressMax == other.progressMax &&
            progressIndeterminate == other.progressIndeterminate && appIconPng.contentEquals(other.appIconPng) &&
            subText == other.subText && alertOnce == other.alertOnce && group == other.group &&
            groupTitle == other.groupTitle && pictureJpeg.contentEquals(other.pictureJpeg) &&
            iconIsPerson == other.iconIsPerson && silenced == other.silenced && category == other.category

    override fun hashCode(): Int = group.hashCode() * 31 + progress
}

/** One notification posted in the guest, as the agent reads it. */
data class GuestNotice(
    val key: String,
    val packageName: String,
    val appLabel: String,
    val title: String,
    val text: String,
    /** A PNG image of at most [NotificationForwarder.ICON_PIXELS] on a side; empty for none. */
    val iconPng: ByteArray,
    /** The importance of its channel, as NotificationManager numbers it. */
    val importance: Int,
    /** Notification.priority, which apps from before channels still set. */
    val priority: Int,
    val ongoing: Boolean,
    val foregroundService: Boolean,
    val groupSummary: Boolean,
    val clearable: Boolean,
    val whenMillis: Long,
    /** Its actions, in its order ("Pause", "Next"; "Reply", "Mark as read"). */
    val actions: List<NoticeAction> = emptyList(),
    /** The channel it was posted on (Notification.getChannelId()); empty for none. */
    val channelId: String = "",
    /** Its progress, pictures, group and the rest beyond its words. */
    val style: NoticeStyle = NoticeStyle(),
) {
    override fun equals(other: Any?): Boolean =
        other is GuestNotice && key == other.key && packageName == other.packageName &&
            appLabel == other.appLabel && title == other.title && text == other.text &&
            iconPng.contentEquals(other.iconPng) && importance == other.importance &&
            priority == other.priority && ongoing == other.ongoing &&
            foregroundService == other.foregroundService && groupSummary == other.groupSummary &&
            clearable == other.clearable && whenMillis == other.whenMillis &&
            actions == other.actions && style == other.style

    override fun hashCode(): Int = key.hashCode()
}

/** Hears of the guest's notifications, on any thread. */
interface NoticeListener {
    /** The agent may read the notifications now: it is told of each one shown again. */
    fun connected()

    /** A notification was posted, or posted again with new content. */
    fun posted(notice: GuestNotice)

    /** The notification with [key] is gone. */
    fun removed(key: String)
}

/** The guest's notifications, as the agent reaches them. */
interface NotificationSource {
    /** Starts listening; the framework calls [listener] from then on. */
    fun listen(listener: NoticeListener)

    /** The notifications shown now; empty while the agent cannot read them. */
    fun active(): List<GuestNotice>

    /** Runs the notification's content intent, as clicking it does. False when there is no such notification. */
    fun open(key: String): Boolean

    /** Cancels the notification. False when there is no such notification. */
    fun cancel(key: String): Boolean

    /**
     * Runs the notification's action with [index], as pressing its button does. False when
     * there is no such notification or action.
     */
    fun runAction(key: String, index: Int): Boolean = false

    /**
     * Runs the action button the user chose on the host, as pressing it in the shade does:
     * the action at [index] when its title is [title], else the first one titled [title], so
     * an app that changed its buttons since runs the one the user saw. [reply] goes into the
     * action's RemoteInput when it takes one and is not empty. False only when there is no
     * such notification; when no button has the title, nothing runs.
     */
    fun runButton(key: String, index: Int, title: String, reply: String): Boolean = false

    companion object {
        val NONE = object : NotificationSource {
            override fun listen(listener: NoticeListener) = Unit
            override fun active(): List<GuestNotice> = emptyList()
            override fun open(key: String) = false
            override fun cancel(key: String) = false
        }
    }
}

/**
 * Sends the guest's notifications to the host, and acts on what the user does with them
 * there. The guest has no SystemUI: the host's notification centre is where they are seen.
 *
 * Only notifications a person would look at go ([forwardable]). A notification that is
 * posted again with the same key replaces the host's; one that stops being forwardable is
 * removed there. When the agent connects, the host is told of every notification shown.
 *
 * A notification goes with its action buttons, and a button that takes a reply goes with its
 * RemoteInput's label and choices, so the host shows them and a person acts on the
 * notification from the host's notification centre.
 *
 * A click from the host runs the notification's content intent; a dismissal cancels it; a
 * chosen button runs that action, with the reply the user wrote. A key the guest no longer
 * has is answered with its removal, so the host never keeps a notification that does
 * nothing.
 *
 * Every method but [start]'s listener runs on the agent's one thread.
 */
class NotificationForwarder(
    private val ownPackage: String,
    private val source: NotificationSource,
    private val send: (ByteArray) -> Boolean,
    private val log: Log,
    /** Hears of every notification too, on the agent's thread: the apps that run in the background. */
    private val also: NoticeListener? = null,
    private val isConnected: () -> Boolean,
) {
    /** The keys the host has, so a removal is sent only for what it was told of. */
    private val forwarded = mutableSetOf<String>()

    /** Starts listening; [post] runs work on the agent's thread. */
    fun start(post: (() -> Unit) -> Unit) {
        try {
            val forwarder = this
            source.listen(object : NoticeListener {
                override fun connected() {
                    post {
                        forwarder.resend()
                        also?.connected()
                    }
                }

                override fun posted(notice: GuestNotice) {
                    post {
                        forwarder.posted(notice)
                        also?.posted(notice)
                    }
                }

                override fun removed(key: String) {
                    post {
                        forwarder.removed(key)
                        also?.removed(key)
                    }
                }
            })
        } catch (e: Exception) {
            log.warn("cannot read Android's notifications; none reach the host", e)
        }
    }

    /** A new connection: the host has none of the guest's notifications that it can act on. */
    fun connected() = resend()

    private fun resend() {
        if (!isConnected()) return
        forwarded.clear()
        val active = try {
            source.active()
        } catch (e: Exception) {
            log.warn("reading Android's notifications failed", e)
            return
        }
        for (notice in active) posted(notice)
    }

    /** Sends a posted notification to the host, or removes it there when it should not show. */
    fun posted(notice: GuestNotice) {
        if (!isConnected()) return
        if (!forwardable(notice)) {
            if (notice.key in forwarded) removed(notice.key)
            return
        }
        val icon = if (notice.iconPng.size > MAX_ICON_BYTES) {
            log.warn("left out the icon of a notification of ${notice.packageName}: ${notice.iconPng.size} bytes")
            ByteArray(0)
        } else {
            notice.iconPng
        }
        val style = notice.style
        val appIcon = if (style.appIconPng.size > MAX_ICON_BYTES) ByteArray(0) else style.appIconPng
        val picture = if (style.pictureJpeg.size > MAX_PICTURE_BYTES) {
            log.warn("left out the picture of a notification of ${notice.packageName}: ${style.pictureJpeg.size} bytes")
            ByteArray(0)
        } else {
            style.pictureJpeg
        }
        val message = GuestNotification.newBuilder()
            .setKey(notice.key)
            .setPackageName(notice.packageName)
            .setAppLabel(notice.appLabel)
            .setTitle(notice.title.take(MAX_LINE_CHARS))
            .setText(notice.text.take(MAX_TEXT_CHARS))
            .setIconPng(ByteString.copyFrom(icon))
            .setImportance(notice.importance)
            .setHighPriority(highPriority(notice))
            .setClearable(notice.clearable)
            .setWhenMillis(notice.whenMillis)
            .setProgress(style.progress)
            .setProgressMax(style.progressMax)
            .setProgressIndeterminate(style.progressIndeterminate)
            .setAppIconPng(ByteString.copyFrom(appIcon))
            .setSubText(style.subText.take(MAX_LINE_CHARS))
            .setAlertOnce(style.alertOnce)
            .setGroup(style.group.take(MAX_LINE_CHARS))
            .setGroupTitle(style.groupTitle.take(MAX_LINE_CHARS))
            .setPictureJpeg(ByteString.copyFrom(picture))
            .setIconIsPerson(style.iconIsPerson)
            .setOngoing(notice.ongoing)
            .setSilenced(style.silenced)
            .setCategory(style.category.take(MAX_LINE_CHARS))
        for (action in notice.actions.take(MAX_BUTTONS)) {
            message.addButtons(
                NotificationButton.newBuilder()
                    .setTitle(action.title.take(MAX_LINE_CHARS))
                    .setReply(action.reply)
                    .setReplyLabel(action.replyLabel.take(MAX_LINE_CHARS))
                    .addAllReplyChoices(action.replyChoices.take(MAX_CHOICES).map { it.take(MAX_LINE_CHARS) })
                    .setReplyChoicesOnly(action.replyChoicesOnly)
                    .setSemanticAction(action.semanticAction),
            )
        }
        if (send(Envelope.newBuilder().setNotification(message).build().toByteArray())) forwarded += notice.key
    }

    /** The notification is gone from the guest; it goes from the host too. */
    fun removed(key: String) {
        if (!forwarded.remove(key)) return
        sendRemoved(key)
    }

    private fun sendRemoved(key: String) {
        send(Envelope.newBuilder().setNotificationRemoved(NotificationRemoved.newBuilder().setKey(key)).build().toByteArray())
    }

    /** Acts on the frame if it is the user's click, dismissal or chosen button on the host. */
    fun handle(envelope: Envelope): Boolean {
        when (envelope.bodyCase) {
            Envelope.BodyCase.NOTIFICATION_CLICKED -> act(envelope.notificationClicked.key, "open") { source.open(it) }
            Envelope.BodyCase.NOTIFICATION_DISMISSED -> act(envelope.notificationDismissed.key, "cancel") { source.cancel(it) }
            Envelope.BodyCase.NOTIFICATION_BUTTON_CLICKED -> {
                val chosen = envelope.notificationButtonClicked
                act(chosen.key, "run an action of") {
                    source.runButton(it, chosen.button, chosen.title, chosen.replyText.take(MAX_TEXT_CHARS))
                }
            }
            else -> return false
        }
        return true
    }

    private fun act(key: String, what: String, action: (String) -> Boolean) {
        val done = try {
            action(key)
        } catch (e: Exception) {
            log.warn("could not $what a notification the host asked about", e)
            return
        }
        if (!done) {
            log.info("the host asked to $what a notification Android no longer has; removing it there")
            forwarded.remove(key)
            sendRemoved(key)
        }
    }

    /**
     * Whether a person would look at the notification on the host:
     *
     * - Not the agent's own.
     * - Not a group's summary. Android shows a group as its summary with the members under
     *   it; the host's notification centre shows each notification on its own, so the
     *   summary ("3 new messages") would only repeat the members, which are forwarded.
     * - Not the ongoing notice of a foreground service ("syncing", "playing") with no progress.
     *   The host shows such an app in its notification area instead
     *   ([io.github.thisisthepy.dsa.agent.background.BackgroundApps]). One with progress (a
     *   download, an install, an upload) does go, as WSA showed the Play Store's install: the
     *   host shows it as one notification whose bar moves in place, with its buttons
     *   ("Cancel"), and never alerts again for its updates.
     * - Not of minimum importance: Android shows those nowhere but in the shade, folded away.
     * - Not empty: with no title and no text there is nothing to show.
     * - Not the system's notice about the layout of a physical keyboard ([PHYSICAL_KEYBOARD_CHANNEL]).
     */
    fun forwardable(notice: GuestNotice): Boolean = when {
        notice.packageName == ownPackage -> false
        notice.packageName == SYSTEM_PACKAGE && notice.channelId == PHYSICAL_KEYBOARD_CHANNEL -> false
        notice.groupSummary -> false
        notice.ongoing && notice.foregroundService && !notice.style.showsProgress -> false
        notice.importance in 0..IMPORTANCE_MIN -> false
        notice.title.isBlank() && notice.text.isBlank() -> false
        else -> true
    }

    companion object {
        /**
         * The system's notices about a physical keyboard's layout ("Configure DSA keyboard"):
         * the guest's keyboard is the host's keys, whose layout is the host's own, and the
         * guest's layout choice changes nothing the user types.
         */
        const val SYSTEM_PACKAGE = "android"
        const val PHYSICAL_KEYBOARD_CHANNEL = "PHYSICAL_KEYBOARD"

        /** NotificationManager.IMPORTANCE_MIN, IMPORTANCE_HIGH and Notification.PRIORITY_HIGH. */
        const val IMPORTANCE_MIN = 1
        const val IMPORTANCE_HIGH = 4
        const val PRIORITY_HIGH = 1

        /** How large the icon is drawn, on a side: a notification's image is shown at 48 pixels at 200 %. */
        const val ICON_PIXELS = 96

        /** The host takes no larger icon. */
        const val MAX_ICON_BYTES = 64 * 1024

        /** How large a big picture is drawn, on its longer side, and the most bytes the host takes of it. */
        const val PICTURE_PIXELS = 720
        const val MAX_PICTURE_BYTES = 512 * 1024

        /** The host keeps no longer title or body; the rest is cut here, before it crosses. */
        const val MAX_LINE_CHARS = 256
        const val MAX_TEXT_CHARS = 4096

        /** The host keeps no more buttons, nor more choices of a reply, than these. */
        const val MAX_BUTTONS = 5
        const val MAX_CHOICES = 5

        /** Whether the app asked for the notification to interrupt the user. */
        fun highPriority(notice: GuestNotice): Boolean =
            notice.importance >= IMPORTANCE_HIGH || notice.priority >= PRIORITY_HIGH
    }
}
