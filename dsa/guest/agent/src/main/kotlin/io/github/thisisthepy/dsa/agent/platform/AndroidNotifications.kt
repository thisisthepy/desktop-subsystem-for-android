package io.github.thisisthepy.dsa.agent.platform

import android.app.ActivityOptions
import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.RemoteInput
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.drawable.Icon
import android.os.Bundle
import android.os.Parcelable
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification
import android.view.Display
import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.notifications.GuestNotice
import io.github.thisisthepy.dsa.agent.notifications.NoticeAction
import io.github.thisisthepy.dsa.agent.notifications.NoticeListener
import io.github.thisisthepy.dsa.agent.notifications.NoticeMessage
import io.github.thisisthepy.dsa.agent.notifications.NoticeStyle
import io.github.thisisthepy.dsa.agent.notifications.NoticeText
import io.github.thisisthepy.dsa.agent.notifications.NotificationForwarder
import java.io.ByteArrayOutputStream
import io.github.thisisthepy.dsa.agent.notifications.NotificationSource
import java.util.concurrent.ConcurrentHashMap

/**
 * The guest's notifications, through the agent's notification listener
 * ([HostNotificationListener]).
 *
 * A listener runs only once the user has allowed it, which the guest has no screen to ask.
 * The agent is a platform app holding MANAGE_NOTIFICATION_LISTENERS, so it allows its own
 * listener at start through NotificationManager.setNotificationListenerAccessGranted, the
 * call Settings makes when a person allows one. The call is not in the SDK and is made by
 * reflection.
 *
 * The listener is called by the notification manager in system_server over binder, so it
 * keeps working while the device is in Doze: Doze holds back apps' network, jobs and alarms,
 * not binder calls into a persistent process such as the agent's. A high priority message
 * that wakes an app in Doze, as FCM's do, reaches the listener as soon as the app posts it.
 *
 * Each notification shown is kept by key, so a click from the host can send its content
 * intent, a dismissal can cancel it, and a button chosen on the host can send its action's
 * intent with the reply the user wrote.
 */
class AndroidNotifications(private val context: Context, private val log: Log) : NotificationSource {
    private val shown = ConcurrentHashMap<String, StatusBarNotification>()

    /**
     * Each app's icon as the host shows it, by package and the APK it came from, so a progress
     * notification an app posts many times a second does not draw the icon each time, and an
     * update of the app draws its new icon.
     */
    private val appIcons = ConcurrentHashMap<String, ByteArray>()
    private val themes = FullScreenThemes(context, log)

    @Volatile
    private var listener: NoticeListener? = null

    override fun listen(listener: NoticeListener) {
        this.listener = listener
        current = this
        allowListener()
        // The listener may have connected before the agent started listening.
        HostNotificationListener.instance?.let { connected(it) }
    }

    private fun allowListener() {
        val manager = context.getSystemService(NotificationManager::class.java)
        val component = ComponentName(context, HostNotificationListener::class.java)
        try {
            val granted = NotificationManager::class.java
                .getMethod("isNotificationListenerAccessGranted", ComponentName::class.java)
                .invoke(manager, component) as Boolean
            if (granted) return
            NotificationManager::class.java
                .getMethod("setNotificationListenerAccessGranted", ComponentName::class.java, Boolean::class.javaPrimitiveType)
                .invoke(manager, component, true)
            log.info("allowed the agent's notification listener")
        } catch (e: ReflectiveOperationException) {
            log.warn("could not allow the agent's notification listener; notifications do not reach the host", e)
        } catch (e: SecurityException) {
            log.warn("Android refused the agent its notification listener; notifications do not reach the host", e)
        }
    }

    internal fun connected(service: NotificationListenerService) {
        shown.clear()
        val active = try {
            service.activeNotifications.orEmpty()
        } catch (e: Exception) {
            log.warn("reading the notifications shown failed", e)
            emptyArray()
        }
        for (sbn in active) shown[sbn.key] = sbn
        listener?.connected()
    }

    internal fun posted(service: NotificationListenerService, sbn: StatusBarNotification, ranking: NotificationListenerService.RankingMap?) {
        shown[sbn.key] = sbn
        val notice = try {
            notice(sbn, ranking ?: service.currentRanking)
        } catch (e: Exception) {
            log.warn("could not read a notification of ${sbn.packageName}", e)
            return
        }
        listener?.posted(notice)
        // A group's summary names the group: its members already shown get its title.
        if (sbn.notification.flags and Notification.FLAG_GROUP_SUMMARY != 0 && sbn.notification.group != null) {
            val ranking = ranking ?: service.currentRanking
            for (member in shown.values) {
                if (member.key == sbn.key || member.packageName != sbn.packageName) continue
                if (member.notification.group != sbn.notification.group) continue
                if (member.notification.flags and Notification.FLAG_GROUP_SUMMARY != 0) continue
                try {
                    listener?.posted(notice(member, ranking))
                } catch (e: Exception) {
                    log.warn("could not read a notification of ${member.packageName}", e)
                }
            }
        }
    }

    internal fun removed(sbn: StatusBarNotification) {
        shown.remove(sbn.key)
        listener?.removed(sbn.key)
    }

    override fun active(): List<GuestNotice> {
        val service = HostNotificationListener.instance ?: return emptyList()
        val ranking = service.currentRanking
        return shown.values.mapNotNull { sbn ->
            try {
                notice(sbn, ranking)
            } catch (e: Exception) {
                log.warn("could not read a notification of ${sbn.packageName}", e)
                null
            }
        }
    }

    /**
     * Sends the notification's content intent as the user's click: it may start an activity
     * though no window of the agent is in front, as the agent does for every launch, and it
     * goes to the guest's one display. A notification with no content intent opens its app.
     * One that cancels itself when clicked is cancelled, as SystemUI does.
     */
    @Suppress("DEPRECATION")
    override fun open(key: String): Boolean {
        val sbn = shown[key] ?: return false
        val options = ActivityOptions.makeBasic().setLaunchDisplayId(Display.DEFAULT_DISPLAY)
        options.setPendingIntentBackgroundActivityStartMode(ActivityOptions.MODE_BACKGROUND_ACTIVITY_START_ALLOWED)
        val content = sbn.notification.contentIntent
        if (content != null) {
            try {
                content.send(context, 0, null, null, null, null, options.toBundle())
            } catch (e: PendingIntent.CanceledException) {
                log.warn("the notification's intent was cancelled by its app; opening the app instead", e)
                launch(sbn.packageName, options)
            }
        } else {
            launch(sbn.packageName, options)
        }
        if (sbn.notification.flags and Notification.FLAG_AUTO_CANCEL != 0) cancel(key)
        return true
    }

    private fun launch(packageName: String, options: ActivityOptions) {
        val intent = context.packageManager.getLaunchIntentForPackage(packageName)
        if (intent == null) {
            log.warn("$packageName has nothing to open")
            return
        }
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        // An app that asks for full screen in its theme starts at its window's final size.
        themes.startBounds(intent)?.let { options.setLaunchBounds(it) }
        context.startActivity(intent, options.toBundle())
    }

    /** Sends the action's intent, as pressing its button in the shade does. */
    override fun runAction(key: String, index: Int): Boolean {
        val sbn = shown[key] ?: return false
        val action = sbn.notification.actions?.getOrNull(index) ?: return false
        val intent = action.actionIntent ?: return false
        val options = ActivityOptions.makeBasic().setLaunchDisplayId(Display.DEFAULT_DISPLAY)
        options.setPendingIntentBackgroundActivityStartMode(ActivityOptions.MODE_BACKGROUND_ACTIVITY_START_ALLOWED)
        return try {
            intent.send(context, 0, null, null, null, null, options.toBundle())
            true
        } catch (e: PendingIntent.CanceledException) {
            log.warn("the action of a notification of ${sbn.packageName} was cancelled by its app", e)
            false
        }
    }

    /**
     * Sends the action's intent for the button the user chose on the host, as pressing it in
     * the shade does. A reply goes in as SystemUI puts one: RemoteInput.addResultsToIntent on
     * a fill-in intent, under the RemoteInput's result key, with the reply's source (typed, or
     * one of the choices), so the app reads it with RemoteInput.getResultsFromIntent.
     */
    override fun runButton(key: String, index: Int, title: String, reply: String): Boolean {
        val sbn = shown[key] ?: return false
        val actions = sbn.notification.actions.orEmpty()
        val action = actions.getOrNull(index)?.takeIf { it.title?.toString().orEmpty() == title }
            ?: actions.firstOrNull { it.title?.toString().orEmpty() == title }
        if (action == null) {
            log.warn("a notification of ${sbn.packageName} no longer has the button the user chose; nothing runs")
            return true
        }
        val intent = action.actionIntent
        if (intent == null) {
            log.warn("the button the user chose on a notification of ${sbn.packageName} does nothing")
            return true
        }
        val fillIn = Intent()
        val input = replyInput(action)
        if (input != null && reply.isNotEmpty()) {
            val results = Bundle().apply { putCharSequence(input.resultKey, reply) }
            RemoteInput.addResultsToIntent(arrayOf(input), fillIn, results)
            val picked = input.choices.orEmpty().any { it.toString() == reply }
            RemoteInput.setResultsSource(fillIn, if (picked) RemoteInput.SOURCE_CHOICE else RemoteInput.SOURCE_FREE_FORM_INPUT)
        }
        val options = ActivityOptions.makeBasic().setLaunchDisplayId(Display.DEFAULT_DISPLAY)
        options.setPendingIntentBackgroundActivityStartMode(ActivityOptions.MODE_BACKGROUND_ACTIVITY_START_ALLOWED)
        try {
            intent.send(context, 0, fillIn, null, null, null, options.toBundle())
        } catch (e: PendingIntent.CanceledException) {
            log.warn("the action of a notification of ${sbn.packageName} was cancelled by its app", e)
        }
        return true
    }

    /** The RemoteInput a reply goes to: the first that takes text or offers choices. */
    private fun replyInput(action: Notification.Action): RemoteInput? =
        action.remoteInputs?.firstOrNull { it.allowFreeFormInput || !it.choices.isNullOrEmpty() }

    override fun cancel(key: String): Boolean {
        if (!shown.containsKey(key)) return false
        val service = HostNotificationListener.instance ?: return false
        service.cancelNotification(key)
        return true
    }

    private fun notice(sbn: StatusBarNotification, ranking: NotificationListenerService.RankingMap?): GuestNotice {
        val notification = sbn.notification
        val extras = notification.extras
        val messages = messages(extras)
        val conversation = extras.getCharSequence(Notification.EXTRA_CONVERSATION_TITLE)?.toString().orEmpty()
        val title = extras.getCharSequence(Notification.EXTRA_TITLE)?.toString()?.takeIf { it.isNotBlank() } ?: conversation
        val text = NoticeText.compose(
            text = extras.getCharSequence(Notification.EXTRA_TEXT)?.toString().orEmpty(),
            bigText = extras.getCharSequence(Notification.EXTRA_BIG_TEXT)?.toString().orEmpty(),
            lines = extras.getCharSequenceArray(Notification.EXTRA_TEXT_LINES).orEmpty().map { it.toString() },
            messages = messages.map { it.first },
        )
        val rank = ranking?.let {
            val rank = NotificationListenerService.Ranking()
            if (it.getRanking(sbn.key, rank)) rank else null
        }
        val importance = rank?.importance ?: NotificationManager.IMPORTANCE_DEFAULT
        val pm = context.packageManager
        val label = try {
            pm.getApplicationLabel(pm.getApplicationInfo(sbn.packageName, 0)).toString()
        } catch (e: PackageManager.NameNotFoundException) {
            sbn.packageName
        }
        // A conversation shows its latest sender's picture, round, as Android's shade does.
        val sender = messages.lastOrNull()?.second
        val personIcon = sender?.let { png(it, sbn.packageName) }
        val group = notification.group.orEmpty()
        val style = NoticeStyle(
            progress = extras.getInt(Notification.EXTRA_PROGRESS, 0),
            progressMax = extras.getInt(Notification.EXTRA_PROGRESS_MAX, 0),
            progressIndeterminate = extras.getBoolean(Notification.EXTRA_PROGRESS_INDETERMINATE, false),
            appIconPng = appIcon(sbn.packageName),
            subText = extras.getCharSequence(Notification.EXTRA_SUB_TEXT)?.toString().orEmpty(),
            alertOnce = notification.flags and Notification.FLAG_ONLY_ALERT_ONCE != 0,
            group = group,
            groupTitle = conversation.ifEmpty { groupTitle(sbn, group) },
            pictureJpeg = picture(extras, sbn.packageName),
            iconIsPerson = personIcon != null,
            silenced = rank?.matchesInterruptionFilter() == false,
            category = notification.category.orEmpty(),
        )
        return GuestNotice(
            key = sbn.key,
            packageName = sbn.packageName,
            appLabel = label,
            title = title,
            text = text,
            iconPng = personIcon ?: icon(sbn),
            style = style,
            importance = importance,
            priority = priority(notification),
            ongoing = notification.flags and Notification.FLAG_ONGOING_EVENT != 0,
            foregroundService = notification.flags and Notification.FLAG_FOREGROUND_SERVICE != 0,
            groupSummary = notification.flags and Notification.FLAG_GROUP_SUMMARY != 0,
            clearable = sbn.isClearable,
            whenMillis = notification.`when`,
            actions = notification.actions.orEmpty().map { noticeAction(it) },
            channelId = notification.channelId.orEmpty(),
        )
    }

    private fun noticeAction(action: Notification.Action): NoticeAction {
        val input = replyInput(action)
        return NoticeAction(
            title = action.title?.toString().orEmpty(),
            reply = input != null,
            replyLabel = input?.label?.toString().orEmpty(),
            replyChoices = input?.choices.orEmpty().map { it.toString() },
            replyChoicesOnly = input != null && !input.allowFreeFormInput,
            semanticAction = action.semanticAction,
        )
    }

    @Suppress("DEPRECATION")
    private fun priority(notification: Notification): Int = notification.priority

    /**
     * The notification's large icon (a contact's picture, an album's cover); empty for none.
     * The app's own icon goes apart ([appIcon]), for the host to show the app by, as WSA's
     * toasts showed it in their header. The small icon is a one-colour mask meant for a status
     * bar, which the host has none of.
     */
    private fun icon(sbn: StatusBarNotification): ByteArray = try {
        sbn.notification.getLargeIcon()?.loadDrawable(context)
            ?.let { iconPng(it, NotificationForwarder.ICON_PIXELS) } ?: ByteArray(0)
    } catch (e: Exception) {
        log.warn("could not draw the icon of a notification of ${sbn.packageName}", e)
        ByteArray(0)
    }

    /** [icon] drawn as a PNG image for the host; null when it cannot be drawn. */
    private fun png(icon: Icon, packageName: String): ByteArray? = try {
        icon.loadDrawable(context)?.let { iconPng(it, NotificationForwarder.ICON_PIXELS) }
    } catch (e: Exception) {
        log.warn("could not draw a sender's picture in a notification of $packageName", e)
        null
    }

    /**
     * The app's icon as its launcher shows it: the adaptive icon with its mask, loaded at the
     * density at which it is sharp at [NotificationForwarder.ICON_PIXELS], as the Start menu's
     * icons are. The package manager's own drawable is loaded at the guest display's density,
     * where it is a quarter of that and blurs when drawn larger.
     */
    private fun appIcon(packageName: String): ByteArray = try {
        val pm = context.packageManager
        val app = pm.getApplicationInfo(packageName, 0)
        appIcons.getOrPut("$packageName@${app.sourceDir}") {
            appIcons.keys.removeIf { it.startsWith("$packageName@") }
            sharpIconPng(pm, app, app.icon, NotificationForwarder.ICON_PIXELS) { pm.getApplicationIcon(app) }
        }
    } catch (e: Exception) {
        log.warn("could not draw the icon of $packageName for its notifications", e)
        ByteArray(0)
    }

    /**
     * A conversation's messages (MessagingStyle), oldest first, with each sender's picture
     * when the app gave one.
     */
    private fun messages(extras: Bundle): List<Pair<NoticeMessage, Icon?>> {
        @Suppress("DEPRECATION")
        val bundles: Array<Parcelable> = extras.getParcelableArray(Notification.EXTRA_MESSAGES) ?: return emptyList()
        return bundles.mapNotNull { parcel ->
            val bundle = parcel as? Bundle ?: return@mapNotNull null
            val text = bundle.getCharSequence("text")?.toString() ?: return@mapNotNull null
            val person = bundle.getParcelable("sender_person", android.app.Person::class.java)
            val sender = person?.name?.toString() ?: bundle.getCharSequence("sender")?.toString().orEmpty()
            NoticeMessage(sender, text) to person?.icon
        }
    }

    /** The title of the group the notification is in: its summary's sub text or title. */
    private fun groupTitle(sbn: StatusBarNotification, group: String): String {
        if (group.isEmpty()) return ""
        val summary = shown.values.firstOrNull {
            it.packageName == sbn.packageName && it.notification.group == group &&
                it.notification.flags and Notification.FLAG_GROUP_SUMMARY != 0
        } ?: return ""
        val extras = summary.notification.extras
        return (extras.getCharSequence(Notification.EXTRA_SUMMARY_TEXT) ?: extras.getCharSequence(Notification.EXTRA_SUB_TEXT)
            ?: extras.getCharSequence(Notification.EXTRA_TITLE))?.toString().orEmpty()
    }

    /**
     * A BigPictureStyle's picture as a JPEG image, at most [NotificationForwarder.PICTURE_PIXELS]
     * on its longer side; empty for none.
     */
    private fun picture(extras: Bundle, packageName: String): ByteArray = try {
        val bitmap = extras.getParcelable(Notification.EXTRA_PICTURE, Bitmap::class.java)
            ?: extras.getParcelable(Notification.EXTRA_PICTURE_ICON, Icon::class.java)?.loadDrawable(context)?.let { drawable ->
                val width = drawable.intrinsicWidth.coerceAtLeast(1)
                val height = drawable.intrinsicHeight.coerceAtLeast(1)
                val scale = minOf(1f, NotificationForwarder.PICTURE_PIXELS.toFloat() / maxOf(width, height))
                val drawn = Bitmap.createBitmap((width * scale).toInt().coerceAtLeast(1), (height * scale).toInt().coerceAtLeast(1), Bitmap.Config.ARGB_8888)
                drawable.setBounds(0, 0, drawn.width, drawn.height)
                drawable.draw(android.graphics.Canvas(drawn))
                drawn
            }
        if (bitmap == null) {
            ByteArray(0)
        } else {
            val longer = maxOf(bitmap.width, bitmap.height)
            val scaled = if (longer > NotificationForwarder.PICTURE_PIXELS) {
                val scale = NotificationForwarder.PICTURE_PIXELS.toFloat() / longer
                Bitmap.createScaledBitmap(bitmap, (bitmap.width * scale).toInt().coerceAtLeast(1), (bitmap.height * scale).toInt().coerceAtLeast(1), true)
            } else {
                bitmap
            }
            var quality = 85
            var jpeg: ByteArray
            do {
                val out = ByteArrayOutputStream()
                scaled.compress(Bitmap.CompressFormat.JPEG, quality, out)
                jpeg = out.toByteArray()
                quality -= 20
            } while (jpeg.size > NotificationForwarder.MAX_PICTURE_BYTES && quality > 20)
            if (scaled !== bitmap) scaled.recycle()
            jpeg
        }
    } catch (e: Exception) {
        log.warn("could not draw the picture of a notification of $packageName", e)
        ByteArray(0)
    }

    companion object {
        /** The one the listener service reports to. */
        @Volatile
        internal var current: AndroidNotifications? = null
    }
}

/**
 * The agent's notification listener. The notification manager binds it once the agent has
 * allowed it, and calls it for every notification. Only the notification manager may bind it
 * (BIND_NOTIFICATION_LISTENER_SERVICE).
 */
class HostNotificationListener : NotificationListenerService() {
    override fun onListenerConnected() {
        instance = this
        AndroidNotifications.current?.connected(this)
    }

    override fun onListenerDisconnected() {
        instance = null
        // The notification manager unbinds a listener when its process restarts or the
        // access is changed; asking keeps notifications coming once it can bind again.
        requestRebind(ComponentName(this, HostNotificationListener::class.java))
    }

    override fun onNotificationPosted(sbn: StatusBarNotification, rankingMap: RankingMap?) {
        AndroidNotifications.current?.posted(this, sbn, rankingMap)
    }

    override fun onNotificationRemoved(sbn: StatusBarNotification, rankingMap: RankingMap?, reason: Int) {
        AndroidNotifications.current?.removed(sbn)
    }

    companion object {
        @Volatile
        internal var instance: HostNotificationListener? = null
    }
}
