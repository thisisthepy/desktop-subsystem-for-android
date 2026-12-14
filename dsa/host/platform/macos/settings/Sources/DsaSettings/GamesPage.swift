import AppKit
import DsaSettingsCore
import SwiftUI

/// Games, top to bottom: the game controllers, each given to Android or kept away, with its
/// battery and a live input test; the key maps' design, with a live preview, the key hints and
/// the press effects; the apps' keyboard to touch maps, which are made on the
/// game's window, with import, export, delete and a switch each; and last game convenience,
/// with "Keep game focus" for the installed games and the apps the user added. An app with it
/// on keeps running while another Android window has the focus, so a game that pauses when it
/// loses the focus plays on. Add app opens a picker of the other installed apps; an added app
/// has a Remove button and a game has none. Select all turns every app of the list on, and
/// pressed again every one off. While the page is shown it follows the controllers as they
/// come, go and move, and the list as apps are installed and uninstalled.
struct GamesPage: View {
    @ObservedObject var vm: GamesViewModel
    let status: StatusFollower

    var body: some View {
        Form {
            Section {
                HStack {
                    Note(text: T("GamesIntro.Text"))
                    Spacer()
                    if vm.isBusy {
                        ProgressView().controlSize(.small)
                            .accessibilityLabel(T("A11y_Loading"))
                    }
                }
            }
            BannerSection(shown: vm.error != nil, kind: .error, title: T("GamesErrorBar.Title"), message: vm.error ?? "")
            controllersSection
            designSection
            keyMapsSection
            Section {
                HStack(alignment: .top) {
                    RowLabel(title: T("GamesKeepFocusCard.Header"), detail: T("GamesKeepFocusCard.Description"))
                    Spacer()
                    Button(T("GamesAddAppButton.Content")) { Task { await vm.openPicker() } }
                        .disabled(vm.isBusy)
                    Button(T("GamesSelectAllButton.Content")) { Task { await vm.selectAll() } }
                        .disabled(vm.isBusy)
                }
                if vm.hasNone {
                    Text(T("GamesNone.Text")).foregroundStyle(.secondary)
                }
                ForEach(vm.apps) { app in
                    HStack(spacing: 10) {
                        PngImage(data: app.icon)
                        Toggle(isOn: Binding(get: { app.keepFocus }, set: { on in Task { await vm.setKeepFocus(app.package, on) } })) {
                            RowLabel(title: app.label, detail: app.detail)
                        }
                        .toggleStyle(.switch)
                        .accessibilityLabel(AccessibleText.itemName(appText, "GamesKeepFocusCard.Header", app.label))
                        if app.removable {
                            Button(T("GamesRemoveButton.Content")) { Task { await vm.remove(app.package) } }
                                .accessibilityLabel(AccessibleText.itemName(appText, "GamesRemoveButton.Content", app.label))
                        }
                    }
                    .disabled(vm.isBusy)
                }
            } header: {
                SectionHeading(text: T("GamesConvenienceHeader.Text"))
            }
        }
        .settingsPage()
        .toolbar {
            Button { Task { await vm.refresh() } } label: { Label(T("GamesRefreshButton.Content"), systemImage: "arrow.clockwise") }
                .disabled(vm.isBusy)
        }
        .sheet(isPresented: Binding(get: { vm.pickerOpen }, set: { shown in if !shown { vm.closePicker() } })) {
            AddGameSheet(vm: vm)
        }
        .task {
            await vm.refresh()
            // Each watch runs dsa as a child process; leaving the page cancels them, which ends
            // dsa.
            await vm.watchPage(appsNews: status.news(), controllersNews: status.news())
        }
        // The list, the picker, the controllers, the key maps and their icons go when the page
        // is left.
        .onDisappear { vm.release() }
    }

    /// Game controllers: every controller this Mac sees, with its switch and input test.
    @ViewBuilder private var controllersSection: some View {
        Section {
            Note(text: T("GamesControllersIntro.Text"))
            if vm.hasNoControllers {
                Note(text: T("GamesControllersNone.Text"))
            }
            if vm.controllersUnwatched {
                Note(text: T("GamesControllersUnwatched.Text"))
            }
            ForEach(vm.controllers) { row in
                ControllerRow(vm: vm, row: row)
            }
        } header: {
            SectionHeading(text: T("GamesControllersHeader.Text"))
        }
    }

    /// The key maps' look: the six designs as cards with the default chosen, a live preview of
    /// it, the key hints and the press effects.
    @ViewBuilder private var designSection: some View {
        Section {
            RowLabel(title: T("GamesDesignCard.Header"), detail: T("GamesDesignCard.Description"))
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 120), spacing: 8)], spacing: 8) {
                ForEach(KeyMapLook.designs, id: \.self) { key in
                    let colors = DesignColors.of(key)
                    Button { Task { await vm.setDefaultDesign(key) } } label: {
                        VStack(alignment: .leading, spacing: 8) {
                            Text(vm.designName(key)).fontWeight(.semibold).foregroundColor(colors.text)
                            Circle().strokeBorder(colors.accent, lineWidth: 2)
                                .frame(width: 30, height: 30)
                                .overlay(Text("W").bold().foregroundColor(colors.accent))
                        }
                        .padding(10)
                        .frame(maxWidth: .infinity, minHeight: 76, alignment: .topLeading)
                        .background(RoundedRectangle(cornerRadius: 6).fill(colors.panel))
                        .overlay(RoundedRectangle(cornerRadius: 6)
                            .strokeBorder(vm.look.design == key ? Color.accentColor : .clear, lineWidth: 2))
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(vm.designName(key))
                    .accessibilityAddTraits(vm.look.design == key ? .isSelected : [])
                }
            }
            DesignPreview(name: vm.designName(vm.look.design), colors: DesignColors.of(vm.look.design))
            Toggle(T("GamesHintsCard.Header"), isOn: Binding(get: { vm.look.hints }, set: { on in Task { await vm.setKeyHints(on) } }))
                .toggleStyle(.switch)
            Toggle(T("GamesPressEffectsCard.Header"), isOn: Binding(get: { vm.look.pressEffects }, set: { on in Task { await vm.setPressEffects(on) } }))
                .toggleStyle(.switch)
        } header: {
            SectionHeading(text: T("GamesDesignHeader.Text"))
        }
        .disabled(vm.isBusy)
    }

    /// Keyboard to touch mapping: every app's key map, with Import for a map file.
    @ViewBuilder private var keyMapsSection: some View {
        Section {
            HStack(alignment: .top) {
                RowLabel(title: T("GamesKeyMapCard.Header"), detail: T("GamesKeyMapCard.Description"))
                Spacer()
                Button(T("GamesKeyMapImportButton.Content")) { importKeyMap() }
                    .disabled(vm.isBusy)
            }
            if let notice = vm.keyMapNotice {
                Note(text: notice)
            }
            if vm.hasNoKeyMaps {
                Note(text: T("GamesKeyMapNone.Text"))
            }
            ForEach(vm.keyMaps) { map in
                HStack(spacing: 10) {
                    PngImage(data: map.icon)
                    RowLabel(title: map.label, detail: map.detail)
                    Spacer()
                    Picker(T("GamesKeyMapDesign.Text"), selection: Binding(get: { map.design }, set: { key in Task { await vm.setAppDesign(map.package, key) } })) {
                        ForEach(map.designs, id: \.key) { choice in
                            Text(choice.name).tag(choice.key)
                        }
                    }
                    .labelsHidden()
                    .fixedSize()
                    .accessibilityLabel(AccessibleText.itemName(appText, "GamesKeyMapDesign.Text", map.label))
                    Button(T("GamesKeyMapExportButton.Content")) { exportKeyMap(map) }
                        .accessibilityLabel(AccessibleText.itemName(appText, "GamesKeyMapExportButton.Content", map.label))
                    Button(T("GamesKeyMapDeleteButton.Content")) { Task { await vm.deleteKeyMap(map.package) } }
                        .accessibilityLabel(AccessibleText.itemName(appText, "GamesKeyMapDeleteButton.Content", map.label))
                    Toggle(T("GamesKeyMapCard.Header"), isOn: Binding(get: { map.on }, set: { on in Task { await vm.setKeyMapOn(map.package, on) } }))
                        .toggleStyle(.switch)
                        .labelsHidden()
                        .accessibilityLabel(AccessibleText.itemName(appText, "GamesKeyMapCard.Header", map.label))
                }
                .disabled(vm.isBusy)
            }
        } header: {
            SectionHeading(text: T("GamesKeyMapHeader.Text"))
        }
    }

    /// Import: asks for a key map file and adds the map for the app the file names.
    private func importKeyMap() {
        if let file = Shell.askKeyMapToImport() {
            Task { await vm.importKeyMap(file) }
        }
    }

    /// Export: asks where to write the app's key map, and writes it there.
    private func exportKeyMap(_ map: KeyMapRow) {
        if let file = Shell.askKeyMapExportPath(map.package) {
            Task { await vm.exportKeyMap(map.package, file) }
        }
    }
}

/// One controller: its name, how it is connected and its battery, with its Connect to Android
/// switch, and the input test folded under it. The row stays while the controller stays
/// connected, and its values change in place as the watch reports them.
struct ControllerRow: View {
    @ObservedObject var vm: GamesViewModel
    @ObservedObject var row: GamepadRow

    var body: some View {
        DisclosureGroup {
            VStack(alignment: .leading, spacing: 6) {
                Text(T("GamesControllerTestHeader.Text"))
                Text(row.values)
                    .font(.system(.callout, design: .monospaced))
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityLabel(AccessibleText.itemName(appText, "GamesControllerTestHeader.Text", row.name))
                    .accessibilityValue(row.values)
                if row.rumble {
                    Button(T("GamesControllerRumbleButton.Content")) { Task { await vm.rumble(row.key) } }
                        .disabled(vm.isBusy)
                        .accessibilityLabel(AccessibleText.itemName(appText, "GamesControllerRumbleButton.Content", row.name))
                }
            }
        } label: {
            HStack(spacing: 10) {
                Image(systemName: "gamecontroller")
                    .font(.title2)
                    .foregroundStyle(.secondary)
                    .frame(width: 32)
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 2) {
                    RowLabel(title: row.name, detail: row.detail)
                    if row.hasBattery {
                        Note(text: row.battery)
                    }
                }
                Spacer()
                Toggle(T("GamesControllerAndroid.Text"), isOn: Binding(get: { row.android }, set: { on in Task { await vm.setControllerAndroid(row.key, on) } }))
                    .toggleStyle(.switch)
                    .disabled(vm.isBusy)
                    .accessibilityLabel(AccessibleText.itemName(appText, "GamesControllerAndroid.Text", row.name))
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel(AccessibleText.itemName(appText, "GamesControllerTestHeader.Text", row.name))
    }
}

/// Add app: the installed apps that are not on the list, with a search, each with a box to
/// pick it. Add puts the ones picked on the list.
struct AddGameSheet: View {
    @ObservedObject var vm: GamesViewModel

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text(T("GamesPickerHeader.Text")).font(.headline)
            TextField(T("GamesPickerSearch.PlaceholderText"), text: $vm.pickerSearch)
                .textFieldStyle(.roundedBorder)
                .accessibilityLabel(T("GamesPickerSearch.PlaceholderText"))
            if vm.pickerHasNone {
                Text(T("GamesPickerNone.Text")).foregroundStyle(.secondary)
            }
            if vm.pickerHasNoMatches {
                Text(T("GamesPickerNoMatch.Text")).foregroundStyle(.secondary)
            }
            List(vm.pickerApps) { app in
                Toggle(isOn: Binding(get: { app.picked }, set: { vm.setPicked(app.package, $0) })) {
                    HStack(spacing: 10) {
                        PngImage(data: app.icon)
                        RowLabel(title: app.label, detail: app.package)
                    }
                }
                .toggleStyle(.checkbox)
                .accessibilityLabel(app.label)
            }
            .frame(minHeight: 280)
            HStack {
                Spacer()
                Button(T("GamesPickerCancelButton.Content")) { vm.closePicker() }
                    .keyboardShortcut(.cancelAction)
                Button(T("GamesPickerAddButton.Content")) { Task { await vm.addPicked() } }
                    .keyboardShortcut(.defaultAction)
                    .disabled(!vm.canAddPicked)
            }
        }
        .padding(20)
        .frame(width: 480)
    }
}

/// The colours a design's card and preview show: its panel, accent and text.
struct DesignColors {
    var panel, accent, text: Color

    static func of(_ key: String) -> DesignColors {
        func rgb(_ value: UInt32, _ alpha: Double = 1) -> Color {
            Color(red: Double((value >> 16) & 0xff) / 255, green: Double((value >> 8) & 0xff) / 255,
                  blue: Double(value & 0xff) / 255, opacity: alpha)
        }
        switch key {
        case "tactical": return DesignColors(panel: rgb(0x0D0B06, 0.9), accent: rgb(0xFFB000), text: rgb(0xFFF3D6))
        case "fantasy": return DesignColors(panel: rgb(0x2A1C10, 0.94), accent: rgb(0xE8C27A), text: rgb(0xF5E6C8))
        case "neon": return DesignColors(panel: rgb(0x0A0418, 0.9), accent: rgb(0xFF2BD6), text: rgb(0xF8E8FF))
        case "casual": return DesignColors(panel: rgb(0xFFFFFF, 0.95), accent: rgb(0xFF7A45), text: rgb(0x3A2E2A))
        case "arcade": return DesignColors(panel: rgb(0x101018, 0.94), accent: rgb(0xFFD23F), text: rgb(0xFFFFFF))
        default: return DesignColors(panel: rgb(0x070B10, 0.9), accent: rgb(0x00E5FF), text: rgb(0xE6F7FF))
        }
    }
}

/// The live preview of a design: a joystick and a key in its colours, as a game shows them.
struct DesignPreview: View {
    var name: String
    var colors: DesignColors

    var body: some View {
        HStack(spacing: 24) {
            Circle().fill(colors.panel)
                .overlay(Circle().strokeBorder(colors.accent, lineWidth: 2))
                .overlay(Text("WASD").bold().foregroundColor(colors.accent))
                .frame(width: 76, height: 76)
            RoundedRectangle(cornerRadius: 8).fill(colors.panel)
                .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(colors.accent, lineWidth: 2))
                .overlay(Text("Space").font(.caption).foregroundColor(colors.text))
                .frame(width: 48, height: 48)
            Text(name).font(.headline).foregroundColor(colors.text)
            Spacer()
        }
        .padding(16)
        .frame(height: 120)
        .background(RoundedRectangle(cornerRadius: 6).fill(Color(red: 0.106, green: 0.125, blue: 0.188)))
        .accessibilityElement(children: .combine)
    }
}
