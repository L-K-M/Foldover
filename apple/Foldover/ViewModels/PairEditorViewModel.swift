import Foundation
import Observation

/// The locator prefix `PairRoot` uses to detect an SFTP folder.
private let sftpScheme = "sftp://"

enum PairFolderSide: Hashable {
    case left
    case right
}

@Observable
@MainActor
final class PairEditorViewModel: Identifiable {
    let id = UUID()
    private let store: PairStore
    /// Paired Macs and their folders; nil hides the choice.
    private let macs: MacToMacStore?
    private let editing: SyncPair?
    var name: String
    var mode: PairMode {
        didSet {
            guard mode != oldValue else { return }
            // Only a Backup's target may go without records.
            if backupTarget == nil { options.records = .both }
            queueReadinessCheck()
            syncHomeBackupPreset()
        }
    }
    var options: PairOptions {
        didSet {
            if options.syncModificationTimes != oldValue.syncModificationTimes
                || options.syncExtendedAttributes != oldValue.syncExtendedAttributes
                || options.syncPermissions != oldValue.syncPermissions
                || options.records != oldValue.records {
                queueReadinessCheck()
            }
        }
    }
    private(set) var left: SelectedFolder?
    private(set) var right: SelectedFolder?
    private(set) var isSaving = false
    private(set) var errorMessage: String?
    private(set) var savedPairID: String?
    /// What the agent says will not work as expected with the picked
    /// folders (PLAN.md §3.6); these never block saving, unlike
    /// `recordsWarning`, `overlapWarning` and `uncheckedWarning`.
    private(set) var readinessWarnings: [String] = []
    /// Folders that cannot hold Foldover's `.foldover` records.
    private(set) var recordsRefused: Set<FolderSide> = []
    /// Folders another pair already claims: the overlapping side and the
    /// other pair's name, from the latest check.
    private(set) var folderOverlaps: [(side: FolderSide, pairName: String)] = []
    /// Pairs with a folder that is there but cannot be read, so the picked
    /// folders cannot be checked against it, from the latest check.
    private(set) var uncheckedPairs: [String] = []
    /// SMB servers found on the local network (PLAN.md §3.8); empty
    /// until the browse answers.
    private(set) var nearbyServers: [NearbyServer] = []
    /// The SFTP folder being typed or browsed to (PLAN.md §4.3).
    var serverLocator = ""
    /// The folders in `serverLocator`'s folder once browsed.
    private(set) var serverListing: ServerListing?
    private(set) var isBrowsingServer = false
    private(set) var serverBrowseError: String?
    private var checkTask: Task<Void, Never>?
    private var checkGeneration = 0
    private var serversTask: Task<Void, Never>?
    /// Only the latest browse answers, when a person clicks faster than
    /// the server replies.
    private var browseGeneration = 0
    /// Tracks which filter rules were auto-added by the home backup preset.
    /// Only these rules are removed when the preset is disabled or the
    /// source/mode changes away from a home backup.
    private var autoAddedHomeExclusionRules: Set<String> = []
    /// Whether the user has explicitly edited any auto-added home exclusion
    /// rule, preventing automatic re-addition after removal.
    private var userEditedHomeExclusions = false

    init(store: PairStore, editing: SyncPair? = nil, macs: MacToMacStore? = nil) {
        self.store = store
        self.macs = macs
        self.editing = editing
        name = editing?.settings.name ?? ""
        mode = editing?.settings.mode ?? .sync
        options = editing?.settings.options ?? .defaults
        left = editing?.settings.left
        right = editing?.settings.right
        queueReadinessCheck()
        serversTask = Task { await refreshNearbyServers() }
    }

    var title: String { editing == nil ? String(localized: "New Pair") : String(localized: "Edit Pair") }
    var canSave: Bool { !isSaving && !name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && left != nil && right != nil && durabilityWarning == nil && canaryWarning == nil && dailyWarning == nil && recordsWarning == nil && overlapWarning == nil && uncheckedWarning == nil }

    private var backupTarget: FolderSide? { Self.backupTarget(mode) }

    /// The folder a Backup copies to; nil for Sync and Mirror.
    private static func backupTarget(_ mode: PairMode) -> FolderSide? {
        switch mode {
        case .backupLeft: .b
        case .backupRight: .a
        case .sync, .mirrorLeft, .mirrorRight: nil
        }
    }

    /// The choice to keep nothing in a Backup's target, offered once the
    /// target cannot hold Foldover's records, or once made.
    var offersKeepingNothing: Bool {
        guard let target = backupTarget else { return false }
        return recordsRefused.contains(target) || options.records == .sourceOnly
    }

    var keepsNothingInTarget: Bool {
        get { options.records == .sourceOnly }
        set { options.records = newValue ? .sourceOnly : .both }
    }

    var keepingNothingTitle: String {
        String(localized: "Keep nothing in \(PairSyncViewModel.folderName(backupTarget ?? .b))")
    }

    /// What a Backup target without records gives up (PLAN.md §3.6).
    var keepingNothingExplanation: String {
        let target = PairSyncViewModel.folderName(backupTarget ?? .b)
        return String(localized: "Foldover keeps no .foldover folder in \(target): files a sync replaces there are deleted, not archived, Undo isn't available, and another Mac syncing to it at the same time goes unnoticed.")
    }

    /// Whether the user must approve each sync preview before changes apply.
    var requiresSyncApproval: Bool {
        get { options.reviewPolicy == .required }
        set { options.reviewPolicy = newValue ? .required : .automatic }
    }

    /// Whether unusually large removals are stopped for review.
    var stopsLargeRemovals: Bool {
        get { options.removalProtection == .enabled }
        set { options.removalProtection = newValue ? .enabled : .disabled }
    }

    /// Whether every SFTP folder of the pair, not only a Backup's or
    /// Mirror's target, skips reading files whose size, date,
    /// permissions and owner are unchanged (ADR 0057).
    var trustsRemoteStatsEverywhere: Bool {
        get { options.remoteStats == .everywhere }
        set { options.remoteStats = newValue ? .everywhere : .targets }
    }

    /// A folder that cannot hold Foldover's records can only be a
    /// Backup's target that keeps none (PLAN.md §3.6); until it is,
    /// saving is blocked, since every sync would fail.
    var recordsWarning: String? {
        let refused = [FolderSide.a, .b].filter { side in
            recordsRefused.contains(side) && !(side == backupTarget && options.records == .sourceOnly)
        }
        if refused.count > 1 {
            return String(localized: "Neither folder can hold Foldover's .foldover folder, so they cannot be paired: a Backup's source needs one.")
        }
        guard let refused = refused.first else { return nil }
        let name = PairSyncViewModel.folderName(refused)
        if refused == backupTarget {
            return String(localized: "\(name) can't hold Foldover's .foldover folder. To back up to it, turn on “Keep nothing in \(name)”.")
        }
        return String(localized: "\(name) can't hold Foldover's .foldover folder, so it can only be a Backup's target. Choose a Backup to \(name), then keep nothing in it.")
    }

    /// Saving refuses while another pair's folder cannot be read: whether
    /// the picked folders overlap it is unknown (ADR 0048). One sentence
    /// per pair, then what to do.
    var uncheckedWarning: String? {
        guard !uncheckedPairs.isEmpty else { return nil }
        var sentences = uncheckedPairs.map { pairName in
            String(localized: "A folder of “\(pairName)” can't be read, so these folders can't be checked against it.")
        }
        sentences.append(String(localized: "Connect it, or give Foldover access to it, to save."))
        return sentences.joined(separator: " ")
    }

    /// A folder another pair already uses can be shared only as a
    /// Mirror's or Backup's source; saving refuses anything else, so the
    /// editor blocks it (PLAN.md §3.6). One sentence per overlapping
    /// side, then the rule.
    var overlapWarning: String? {
        guard !folderOverlaps.isEmpty else { return nil }
        var sentences = folderOverlaps.map { overlap in
            String(localized: "\(PairSyncViewModel.folderName(overlap.side)) overlaps a folder of “\(overlap.pairName)”.")
        }
        sentences.append(String(localized: "Pairs can share a folder only as the source of a Mirror or Backup."))
        return sentences.joined(separator: " ")
    }

    /// Exclusion rules as editable text, one per line. The text is kept as
    /// typed, blank lines included, because the rules box is bound live and
    /// dropping a newline here would stop a person from starting the next
    /// rule; blank rules are left out where the pair is saved instead. Only
    /// line-ending spellings are normalized, so a pasted list keeps its rules.
    var filterText: String {
        get { options.filters.joined(separator: "\n") }
        set {
            let lines = newValue.replacingOccurrences(of: "\r\n", with: "\n")
                .replacingOccurrences(of: "\r", with: "\n")
            let newFilters = lines.split(separator: "\n", omittingEmptySubsequences: false)
                .map(String.init)
            if autoAddedHomeExclusionRules.contains(where: { !newFilters.contains($0) }) {
                userEditedHomeExclusions = true
            }
            options.filters = newFilters
            autoAddedHomeExclusionRules.formIntersection(Set(newFilters))
        }
    }

    // MARK: Home backup presets

    /// The backup source folder, depending on the mode direction.
    private var backupSource: SelectedFolder? {
        switch mode {
        case .backupLeft: left
        case .backupRight: right
        case .sync, .mirrorLeft, .mirrorRight: nil
        }
    }

    /// True when the backup source is the current user's home directory.
    var sourceIsHome: Bool {
        guard let source = backupSource else { return false }
        return store.folderIsHome(source)
    }

    /// Reflect saved rules too, without opting existing pairs into defaults.
    var homeBackupPresetEnabled: Bool {
        get {
            guard sourceIsHome else { return false }
            let presetRules = PairStore.homeBackupCacheExclusions
            return presetRules.allSatisfy { options.filters.contains($0) }
        }
        set {
            guard sourceIsHome else { return }
            if newValue {
                userEditedHomeExclusions = false
                applyHomeBackupCacheExclusions()
            } else {
                removePresetCacheRules()
                userEditedHomeExclusions = true
            }
        }
    }

    private func applyHomeBackupCacheExclusions() {
        let presetRules = PairStore.homeBackupCacheExclusions
        for rule in presetRules where !options.filters.contains(rule) {
            options.filters.append(rule)
            autoAddedHomeExclusionRules.insert(rule)
        }
    }

    private func removePresetCacheRules() {
        let presetRules = Set(PairStore.homeBackupCacheExclusions)
        options.filters.removeAll { presetRules.contains($0) }
        autoAddedHomeExclusionRules.removeAll()
    }

    private func removeAutoAddedHomeExclusions() {
        options.filters.removeAll { autoAddedHomeExclusionRules.contains($0) }
        autoAddedHomeExclusionRules.removeAll()
    }

    /// Clean up automatic defaults even after an edit, while preserving
    /// custom rules and the user's decision not to restore defaults.
    private func syncHomeBackupPreset() {
        guard sourceIsHome else {
            removeAutoAddedHomeExclusions()
            return
        }
        guard editing == nil, !userEditedHomeExclusions else { return }
        applyHomeBackupCacheExclusions()
    }

    /// Add the rules from an explicitly chosen home exclusion preset,
    /// appending without duplicates. Only applies when the source is home.
    func addHomeExclusionPreset(_ preset: PairStore.HomeExclusionPreset) {
        guard sourceIsHome else { return }
        let presetRules = preset.rules
        for rule in presetRules where !options.filters.contains(rule) {
            options.filters.append(rule)
        }
    }

    /// Explanation text shown when the home backup preset is available.
    var homeBackupPresetNote: String {
        String(localized: "Cache exclusions can be edited below. Existing target copies stay untouched.")
    }

    static let saveHelperText: String = String(localized: "Saved changes apply to the next preview or sync when one is already running.")

    /// The options to store: the rules as typed, without the blank lines
    /// between them, which gitignore ignores anyway. A line break counts as
    /// blank too, since the agent refuses a rule that carries one.
    private var storableOptions: PairOptions {
        var options = options
        options.filters = options.filters.filter {
            !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        }
        return options
    }

    /// Sizes in whole decimal megabytes, as Finder shows them.
    private static let bytesPerMegabyte: UInt64 = 1_000_000
    private static let suggestedLimitMegabytes: UInt64 = 1_000

    var limitsSize: Bool {
        get { options.sizeLimit != nil }
        set {
            options.sizeLimit = newValue
                ? options.sizeLimit ?? Self.suggestedLimitMegabytes * Self.bytesPerMegabyte
                : nil
        }
    }

    var sizeLimitMegabytes: Int {
        get { Int(clamping: (options.sizeLimit ?? 0) / Self.bytesPerMegabyte) }
        set {
            let megabytes = min(UInt64(max(1, newValue)), UInt64.max / Self.bytesPerMegabyte)
            options.sizeLimit = megabytes * Self.bytesPerMegabyte
        }
    }

    /// Copy rates in whole decimal megabytes per second.
    private static let suggestedBandwidthMegabytesPerSecond: UInt64 = 10

    var limitsBandwidth: Bool {
        get { options.bandwidthLimit != nil }
        set {
            options.bandwidthLimit = newValue
                ? options.bandwidthLimit ?? Self.suggestedBandwidthMegabytesPerSecond * Self.bytesPerMegabyte
                : nil
        }
    }

    var bandwidthLimitMegabytesPerSecond: Int {
        get { Int(clamping: (options.bandwidthLimit ?? 0) / Self.bytesPerMegabyte) }
        set {
            let megabytes = min(UInt64(max(1, newValue)), UInt64.max / Self.bytesPerMegabyte)
            options.bandwidthLimit = megabytes * Self.bytesPerMegabyte
        }
    }

    private static let suggestedAgeDays: UInt32 = 365
    private static let maxAgeDays: UInt32 = 36_500

    var limitsAge: Bool {
        get { options.ageLimit != nil }
        set { options.ageLimit = newValue ? options.ageLimit ?? Self.suggestedAgeDays : nil }
    }

    var ageLimitDays: Int {
        get { Int(options.ageLimit ?? 0) }
        set { options.ageLimit = UInt32(min(max(1, newValue), Int(Self.maxAgeDays))) }
    }

    /// The file the run checks before it writes, as editable text. Empty
    /// means none; surrounding whitespace and a leading "/" are forgiven.
    var canary: String {
        get { options.canary.map { String(decoding: $0, as: UTF8.self) } ?? "" }
        set {
            var text = newValue.trimmingCharacters(in: .whitespacesAndNewlines)
            if text.hasPrefix("/") { text.removeFirst() }
            options.canary = text.isEmpty ? nil : Data(text.utf8)
        }
    }

    /// A canary names a file inside the synced folders, never inside
    /// `.foldover`, the pair's own state folder.
    var canaryWarning: String? {
        guard let canary = options.canary else { return nil }
        let components = canary.split(separator: UInt8(ascii: "/"), omittingEmptySubsequences: false)
        let reserved = components.first == Data(".foldover".utf8)
        let malformed = components.contains { $0.isEmpty || $0 == Data(".".utf8) || $0 == Data("..".utf8) }
        guard reserved || malformed else { return nil }
        return String(localized: "Name a file inside the synced folders, like docs/canary.txt; the .foldover folder is not allowed.")
    }

    /// The daily schedule a new Daily choice starts with: 02:00, all days.
    static let defaultDaily: SyncSchedule = .daily(minutes: 2 * 60, days: Set(SyncDay.allCases))

    /// Fixed choices, plus a stored interval set elsewhere (e.g. the CLI).
    /// The Daily row carries the current daily settings, so it stays the
    /// picker's selection while the time and days are edited.
    var scheduleChoices: [SyncSchedule] {
        let daily = if case .daily = options.schedule { options.schedule } else { Self.defaultDaily }
        var choices: [SyncSchedule] = [.manual, .onChange, .every(minutes: 5), .every(minutes: 15),
                                       .every(minutes: 60), .every(minutes: 24 * 60), daily]
        if !choices.contains(options.schedule) { choices.append(options.schedule) }
        return choices
    }

    /// How quickly "When files change" notices changes (PLAN.md §4.8):
    /// this Mac's own at once, other computers' on shares and servers by
    /// looking every few minutes.
    var scheduleNote: String? {
        guard options.schedule == .onChange else { return nil }
        return String(localized: "Syncs 10 seconds after changes stop, or after 5 minutes of nonstop changes. Shares and SFTP servers are checked for other computers' changes every 5 minutes, and both folders are compared in full every hour.")
    }

    /// The Daily time and weekday controls are shown only for Daily.
    var showsDailySettings: Bool {
        if case .daily = options.schedule { true } else { false }
    }

    /// Minutes after local midnight the daily schedule runs.
    var dailyMinutes: Int {
        get {
            if case .daily(let minutes, _) = options.schedule { Int(minutes) } else { 2 * 60 }
        }
        set {
            if case .daily(_, let days) = options.schedule {
                options.schedule = .daily(minutes: UInt32(min(1439, max(0, newValue))), days: days)
            }
        }
    }

    /// `dailyMinutes` as a `Date` on a fixed day, for the time picker.
    var dailyTime: Date {
        get {
            Calendar.current.date(
                bySettingHour: dailyMinutes / 60, minute: dailyMinutes % 60, second: 0,
                of: Date(timeIntervalSince1970: 0)
            ) ?? Date(timeIntervalSince1970: 0)
        }
        set {
            let parts = Calendar.current.dateComponents([.hour, .minute], from: newValue)
            dailyMinutes = (parts.hour ?? 0) * 60 + (parts.minute ?? 0)
        }
    }

    /// The weekdays the daily schedule runs on.
    var dailyDays: Set<SyncDay> {
        get {
            if case .daily(_, let days) = options.schedule { days } else { Set(SyncDay.allCases) }
        }
        set {
            if case .daily(let minutes, _) = options.schedule {
                options.schedule = .daily(minutes: minutes, days: newValue)
            }
        }
    }

    static func scheduleTitle(_ schedule: SyncSchedule, locale: Locale = .autoupdatingCurrent) -> String {
        switch schedule {
        case .manual: String(localized: "Only when I click Sync Now")
        case .onChange: String(localized: "When files change")
        case .every(60): String(localized: "Every hour")
        case .every(1440): String(localized: "Every day")
        case .every(let minutes): String(localized: "Every \(minutes) minutes")
        case .daily(let minutes, let days): dailyTitle(minutes: Int(minutes), days: days, locale: locale)
        }
    }

    /// Monday through Friday, the daily schedule titled "Weekdays".
    private static let weekdays: Set<SyncDay> = [.monday, .tuesday, .wednesday, .thursday, .friday]

    /// A time of day as the Mac's clock shows it, "18:00" or "6:00 PM":
    /// the summary must read like the time picker it sits beside.
    private static func timeText(_ minutes: Int, locale: Locale) -> String {
        // A fixed day in UTC: only the hour and minute are formatted.
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = .gmt
        let parts = DateComponents(year: 2001, month: 1, day: 1, hour: minutes / 60, minute: minutes % 60)
        guard let date = calendar.date(from: parts) else {
            return String(format: "%02d:%02d", minutes / 60, minutes % 60)
        }
        // The short style is the locale's own pattern, the one the picker
        // uses: `Date.FormatStyle` drops the leading zero of "02:30".
        let formatter = DateFormatter()
        formatter.locale = locale
        formatter.calendar = calendar
        formatter.timeZone = .gmt
        formatter.dateStyle = .none
        formatter.timeStyle = .short
        return formatter.string(from: date)
    }

    /// "Every day at 02:30", "Weekdays at 6:00 PM" or "Mon, Wed, Fri at 07:15".
    private static func dailyTitle(minutes: Int, days: Set<SyncDay>, locale: Locale) -> String {
        let time = timeText(minutes, locale: locale)
        if days.count == SyncDay.allCases.count {
            return String(localized: "Every day at \(time)")
        }
        if days == weekdays {
            return String(localized: "Weekdays at \(time)")
        }
        let list = SyncDay.allCases.filter(days.contains).map(\.shortName).joined(separator: ", ")
        return String(localized: "\(list) at \(time)")
    }

    /// What the pair will do, rewritten as the settings change.
    var planText: String { Self.planText(mode: mode, options: options) }

    /// What a pair will do, in at most three short sentences (PLAN.md
    /// §3.8): the direction, what happens to deleted files plus any
    /// unusual choices, and when syncs run.
    static func planText(
        mode: PairMode, options: PairOptions, locale: Locale = .autoupdatingCurrent
    ) -> String {
        var consequence = [deletionClause(mode)]
        consequence.append(contentsOf: planDetails(mode: mode, options: options))
        let joined = consequence.joined(separator: "; ")
        let consequenceSentence = "\(joined.prefix(1).uppercased())\(joined.dropFirst())."
        let schedule = scheduleSentence(options.schedule, locale: locale)
        return [directionSentence(mode), consequenceSentence, schedule].joined(separator: " ")
    }

    private static func directionSentence(_ mode: PairMode) -> String {
        switch mode {
        case .sync: String(localized: "Changes in either folder go to the other.")
        case .mirrorLeft: String(localized: "Folder B is made identical to A.")
        case .mirrorRight: String(localized: "Folder A is made identical to B.")
        case .backupLeft: String(localized: "Folder A is copied to Folder B.")
        case .backupRight: String(localized: "Folder B is copied to Folder A.")
        }
    }

    private static func deletionClause(_ mode: PairMode) -> String {
        switch mode {
        case .sync: String(localized: "a file deleted in one folder is archived in the other")
        case .mirrorLeft: String(localized: "files you delete in A are archived in B, never deleted")
        case .mirrorRight: String(localized: "files you delete in B are archived in A, never deleted")
        case .backupLeft: String(localized: "files you delete in A stay in B")
        case .backupRight: String(localized: "files you delete in B stay in A")
        }
    }

    /// When syncs run, from the schedule's own title; daily titles that
    /// name weekdays keep their capitals.
    private static func scheduleSentence(_ schedule: SyncSchedule, locale: Locale) -> String {
        switch schedule {
        case .manual:
            return String(localized: "Syncs only when you click Sync Now.")
        case .daily(let minutes, let days) where days.isEmpty:
            let time = timeText(Int(minutes), locale: locale)
            return String(localized: "Syncs at \(time) once you choose weekdays.")
        case .daily(_, let days) where days.count != SyncDay.allCases.count && days != weekdays:
            return String(localized: "Syncs \(scheduleTitle(schedule, locale: locale)).")
        default:
            let title = scheduleTitle(schedule, locale: locale)
            return String(localized: "Syncs \(title.prefix(1).lowercased())\(title.dropFirst()).")
        }
    }

    /// Metadata choices that differ from the engine's defaults, the skip
    /// rules and limits, and the canary, as clauses in the plan's second
    /// sentence.
    private static func planDetails(mode: PairMode, options: PairOptions) -> [String] {
        let defaults = PairOptions.defaults
        var clauses: [String] = []
        if options.syncPermissions != defaults.syncPermissions {
            clauses.append(options.syncPermissions
                ? String(localized: "permissions and access lists sync")
                : String(localized: "permissions and access lists don't sync"))
        }
        if options.syncExtendedAttributes != defaults.syncExtendedAttributes {
            clauses.append(options.syncExtendedAttributes
                ? String(localized: "tags and other extended attributes sync")
                : String(localized: "tags and other extended attributes don't sync"))
        }
        if options.syncModificationTimes != defaults.syncModificationTimes {
            clauses.append(options.syncModificationTimes
                ? String(localized: "modification dates sync")
                : String(localized: "modification dates don't sync"))
        }
        let skipped = skipClauses(options)
        if !skipped.isEmpty {
            clauses.append(String(localized: "skipped: \(skipped.joined(separator: ", "))"))
        }
        if let canary = options.canary {
            clauses.append(String(localized: "the canary file \(String(decoding: canary, as: UTF8.self)) must stay unchanged in both folders"))
        }
        if options.records == .sourceOnly, let target = backupTarget(mode) {
            clauses.append(String(localized: "files replaced in \(PairSyncViewModel.folderName(target)) are deleted, not archived"))
        }
        return clauses
    }

    /// What the skip rules and limits leave out, e.g. "3 rules" and
    /// "files larger than 1 GB"; empty when nothing is skipped.
    static func skipClauses(_ options: PairOptions) -> [String] {
        var skipped: [String] = []
        let rules = options.filters.filter { !$0.trimmingCharacters(in: .whitespaces).isEmpty }
        if !rules.isEmpty {
            skipped.append(String(localized: "\(rules.count) rules"))
        }
        if let sizeLimit = options.sizeLimit {
            skipped.append(String(localized: "files larger than \(PairSyncViewModel.byteText(sizeLimit))"))
        }
        if let ageLimit = options.ageLimit {
            skipped.append(String(localized: "files unchanged for more than \(ageLimit) days"))
        }
        return skipped
    }

    /// A daily schedule needs at least one weekday; the engine rejects an
    /// empty set, so saving is blocked instead.
    var dailyWarning: String? {
        if case .daily(_, let days) = options.schedule, days.isEmpty {
            String(localized: "Choose at least one weekday.")
        } else {
            nil
        }
    }

    /// Versions depend on synced metadata, so changing it resets sync history.
    var resetsSyncHistory: Bool {
        guard let editing else { return false }
        return !options.syncsSameMetadata(as: editing.settings.options)
    }

    /// Either side is a folder on an SFTP server.
    var usesServerFolder: Bool {
        left?.isServerFolder == true || right?.isServerFolder == true
    }

    /// The default already trusts a one-way target when it keeps records.
    var offersRemoteStatChoice: Bool {
        switch mode {
        case .sync: usesServerFolder
        case .backupLeft, .mirrorLeft:
            left?.isServerFolder == true || (keepsNothingInTarget && right?.isServerFolder == true)
        case .backupRight, .mirrorRight:
            right?.isServerFolder == true || (keepsNothingInTarget && left?.isServerFolder == true)
        }
    }

    /// Standard SFTP cannot atomically confine server-side link changes.
    var serverWarning: String? {
        usesServerFolder ? String(localized: "Use SFTP only with trusted servers. Folder or link changes there can redirect access outside your chosen folder.") : nil
    }

    /// What metadata each side keeps. A server carries file contents,
    /// permissions and whole-second dates, not the rest (ADR 0028).
    var metadataNote: String {
        if usesOtherMac {
            String(localized: "Copies between Macs keep tags, Finder info and other extended attributes, resource forks and file flags. Access control lists don't sync between Macs yet.")
        } else if usesServerFolder {
            String(localized: "SFTP keeps file data, mode bits and whole-second modification times. Extended attributes and ACLs are omitted; resource-fork files cannot be copied.")
        } else {
            String(localized: "Resource forks always sync. Without permissions, a file's executable bit still syncs.")
        }
    }

    /// Power-loss-safe writes need the local endpoint's rename and
    /// drive-flush contract; SFTP offers only per-file fsync (ADR 0028).
    /// A stored "Survive power loss" keeps its picker tag until the
    /// user chooses Standard, so the invalid selection stays visible.
    var durabilityChoices: [PairDurability] {
        usesServerFolder && options.durability == .standard ? [.standard] : PairDurability.allCases
    }

    /// A stored "Survive power loss" choice conflicts with a server
    /// folder; the user must choose Standard before the pair can save.
    var durabilityWarning: String? {
        guard usesServerFolder, options.durability == .full else { return nil }
        return String(localized: "Survive power loss isn't available for SFTP: syncing a file can't promise the server's drive cache is flushed. Choose Standard.")
    }

    /// On a server, writes follow its acknowledged-write policy.
    var durabilityExplanation: String {
        if usesServerFolder {
            String(localized: "Writes follow the server's own durability; SFTP can't make it flush its drive cache.")
        } else {
            options.durability.explanation
        }
    }

    func folderText(_ side: PairFolderSide) -> String {
        guard let folder = side == .left ? left : right else {
            return String(localized: "Choose a folder")
        }
        return macs?.folderName(for: folder.bytes) ?? Self.pathText(folder)
    }

    /// Where the side's folder is, or an invitation to choose one.
    func folderSymbol(_ side: PairFolderSide) -> String {
        (side == .left ? left : right)?.symbolName ?? "folder.badge.plus"
    }

    /// Either side is a folder a paired Mac shares.
    var usesOtherMac: Bool { [left, right].contains { $0?.isPeerFolder == true } }

    var offersOtherMacs: Bool { macs != nil }

    var pairedMacs: [PairedDevice] { macs?.state?.paired ?? [] }

    var otherMacsNote: String {
        pairedMacs.isEmpty
            ? String(localized: "Pair a Mac in Settings › Mac-to-Mac first, then share a folder on it with this Mac.")
            : String(localized: "Only folders that Mac shares with this one are listed.")
    }

    /// Why a paired Mac's folders could not be listed, if they could not.
    var otherMacsError: String? { macs?.error }

    func folders(on mac: PairedDevice) async -> [OfferedShare] {
        await macs?.offered(by: mac.device) ?? []
    }

    /// Use `share` on `mac` as this side's folder.
    func chooseShared(_ share: OfferedShare, on mac: PairedDevice, side: PairFolderSide) {
        let folder = SelectedFolder(bytes: Data("\(peerScheme)\(mac.device)/\(share.id)".utf8))
        switch side {
        case .left: left = folder
        case .right: right = folder
        }
        errorMessage = nil
        queueReadinessCheck()
        syncHomeBackupPreset()
    }

    func chooseFolder(_ result: Result<[URL], Error>, side: PairFolderSide) {
        do {
            guard let url = try result.get().first else { return }
            let folder = try store.folder(from: url)
            switch side {
            case .left: left = folder
            case .right: right = folder
            }
            errorMessage = nil
            queueReadinessCheck()
            syncHomeBackupPreset()
        } catch {
            errorMessage = PairStore.message(for: error)
        }
    }

    /// Use the first dropped folder for `side`; false when none is a folder.
    @discardableResult
    func chooseDropped(_ urls: [URL], side: PairFolderSide) -> Bool {
        guard let folder = MainViewModel.droppedFolders(urls).first else { return false }
        chooseFolder(.success([folder]), side: side)
        return true
    }

    /// Use a folder on an SFTP server, `sftp://[user@]host[:port]/path`.
    /// The agent checks the rest and connects when the pair is saved.
    func chooseServer(_ locator: String, side: PairFolderSide) {
        let locator = locator.trimmingCharacters(in: .whitespacesAndNewlines)
        guard Self.isServerLocator(locator) else {
            errorMessage = Self.serverLocatorHelp
            return
        }
        let folder = SelectedFolder(bytes: Data(locator.utf8))
        switch side {
        case .left: left = folder
        case .right: right = folder
        }
        errorMessage = nil
        queueReadinessCheck()
        syncHomeBackupPreset()
    }

    /// List the folders in `serverLocator`'s folder on its server, to
    /// walk in and out of before choosing one.
    func browseServer() async {
        let locator = serverLocator.trimmingCharacters(in: .whitespacesAndNewlines)
        guard Self.isServerLocator(locator) else {
            serverBrowseError = Self.serverLocatorHelp
            return
        }
        browseGeneration += 1
        let generation = browseGeneration
        isBrowsingServer = true
        serverBrowseError = nil
        do {
            let listing = try await store.browseServer(locator)
            guard generation == browseGeneration else { return }
            serverListing = listing
        } catch {
            guard generation == browseGeneration else { return }
            serverBrowseError = PairStore.message(for: error)
        }
        isBrowsingServer = false
    }

    /// Whether "Use This Folder" has a folder to try: a typed locator or a
    /// highlighted row, which needs no text in the field.
    func canUseServerFolder(highlighted: String?) -> Bool {
        highlighted != nil || !serverLocator.isEmpty
    }

    /// Use `serverLocator` for `side`; false, with the reason shown, when
    /// it does not name a folder on a server. Like an open panel, a row
    /// highlighted in the listing wins over the folder being browsed: a
    /// listed folder, or the enclosing folder.
    func useServerFolder(side: PairFolderSide, highlighted: String? = nil) -> Bool {
        if let highlighted, let listing = serverListing,
           highlighted == listing.parent || listing.folders.contains(where: { $0.locator == highlighted }) {
            serverLocator = highlighted
        }
        let locator = serverLocator.trimmingCharacters(in: .whitespacesAndNewlines)
        guard Self.isServerLocator(locator) else {
            serverBrowseError = Self.serverLocatorHelp
            return false
        }
        chooseServer(locator, side: side)
        return true
    }

    /// Browse into a listed folder, or up to the parent.
    func openServerFolder(_ locator: String) async {
        serverLocator = locator
        await browseServer()
    }

    /// Start over for a new choice of server folder.
    func resetServerBrowser() {
        browseGeneration += 1
        serverLocator = ""
        serverListing = nil
        isBrowsingServer = false
        serverBrowseError = nil
    }

    private static func isServerLocator(_ locator: String) -> Bool {
        locator.hasPrefix(sftpScheme) && locator.dropFirst(sftpScheme.count).contains("/")
    }

    private static var serverLocatorHelp: String {
        String(localized: "Write the folder as sftp://host/path, for example sftp://nas.local/~/Photos.")
    }

    /// Look for file servers on the local network; the browse waits
    /// about two seconds. A failed one keeps the last answer: the list
    /// is advisory, and the SFTP path stays available regardless.
    func refreshNearbyServers() async {
        guard let servers = try? await store.nearbyServers() else { return }
        nearbyServers = servers
    }

    /// Wait for the browse the editor queued; tests use it.
    func awaitNearbyServers() async {
        await serversTask?.value
    }

    /// SMB's well-known port; Finder's `smb://` URLs omit it.
    private static let smbDefaultPort: UInt16 = 445

    /// Where Connect takes `server` in Finder: `smb://host`, with the
    /// port only when it is not the SMB default.
    func serverURL(_ server: NearbyServer) -> URL? {
        if server.port == Self.smbDefaultPort {
            return URL(string: "smb://\(server.host)")
        }
        return URL(string: "smb://\(server.host):\(server.port)")
    }

    /// Ask the agent what will not work as expected with the picked
    /// folders. A failed check keeps the last answer: it is advisory,
    /// and saving reports any real problem itself.
    func refreshReadiness() async {
        checkGeneration += 1
        let generation = checkGeneration
        guard let left, let right else {
            readinessWarnings = []
            recordsRefused = []
            folderOverlaps = []
            uncheckedPairs = []
            return
        }
        let settings = PairSettings(name: name, left: left, right: right, mode: mode, options: options)
        guard let warnings = try? await store.check(settings, editing: editing?.id),
              generation == checkGeneration else { return }
        // Refused records, overlaps and folders that cannot be checked
        // get their own, blocking warnings.
        recordsRefused = Set(warnings.filter { $0.kind == .recordsUnsupported }.map(\.side))
        folderOverlaps = warnings.compactMap { warning in
            guard case .overlap(let pairName) = warning.kind else { return nil }
            return (side: warning.side, pairName: pairName)
        }
        // One sentence per pair: both sides usually wait on the same one.
        var unchecked: [String] = []
        for warning in warnings {
            if case .unverified(let pairName) = warning.kind, !unchecked.contains(pairName) {
                unchecked.append(pairName)
            }
        }
        uncheckedPairs = unchecked
        readinessWarnings = warnings.compactMap(text)
    }

    private func queueReadinessCheck() {
        checkTask = Task { await refreshReadiness() }
    }

    /// Wait for a queued check; tests use it after changing a side or a
    /// metadata choice.
    func awaitReadinessCheck() async {
        await checkTask?.value
    }

    private func text(for warning: PairReadinessWarning) -> String? {
        let side = warning.side
        let other: FolderSide = side == .a ? .b : .a
        switch warning.kind {
        case .cloudManaged(let provider):
            return String(localized: "\(PairSyncViewModel.folderName(side)) is in \(provider), which also syncs it. Two sync engines on one folder can undo each other's changes; prefer a folder outside it.")
        case .metadataUnsupported where (side == .a ? left : right)?.isServerFolder == true:
            return String(localized: "\(PairSyncViewModel.folderName(side)) is on an SFTP server, which keeps no tags or other extended attributes; they will not sync to it.")
        case .metadataUnsupported:
            return String(localized: "\(PairSyncViewModel.folderName(side)) cannot keep tags or other extended attributes; they will not sync to it.")
        case .namesDiffer:
            return String(localized: "\(PairSyncViewModel.folderName(side)) ignores the case of names and \(PairSyncViewModel.folderName(other)) does not: names that differ only in case become conflicts to rename.")
        case .recordsUnsupported:
            // Shown as `recordsWarning` instead.
            return nil
        case .overlap:
            // Shown as `overlapWarning` instead.
            return nil
        case .unverified:
            // Shown as `uncheckedWarning` instead.
            return nil
        }
    }

    func save() async -> Bool {
        guard !isSaving else { return false }
        // Refused records and overlaps must be known before saving, or a
        // pair that can never sync or gets refused slips through while
        // the check runs.
        isSaving = true
        await checkTask?.value
        isSaving = false
        guard canSave, let left, let right else { return false }
        isSaving = true
        errorMessage = nil
        defer { isSaving = false }
        do {
            let saved = try await store.save(PairSettings(
                name: name, left: left, right: right, mode: mode,
                options: storableOptions
            ), editing: editing)
            savedPairID = saved.id
            return true
        } catch {
            errorMessage = PairStore.message(for: error)
            return false
        }
    }

    static func pathText(_ folder: SelectedFolder) -> String {
        String(data: folder.bytes, encoding: .utf8) ?? String(localized: "Path contains non-UTF-8 bytes")
    }
}

extension SelectedFolder {
    /// A folder a paired Mac shares, kept as a `peer://…` locator.
    var isPeerFolder: Bool {
        bytes.starts(with: Data(peerScheme.utf8))
    }

    /// A folder on an SFTP server, kept as an `sftp://…` locator;
    /// the same byte test `PairRoot` applies.
    var isServerFolder: Bool {
        bytes.starts(with: Data(sftpScheme.utf8))
    }

    /// Where the folder is, as an SF Symbol name: an SFTP server, another
    /// Mac, a mounted volume, or this Mac's own disk.
    var symbolName: String {
        if isServerFolder { return "server.rack" }
        if isPeerFolder { return "laptopcomputer" }
        if bytes.starts(with: Data("/Volumes/".utf8)) { return "externaldrive" }
        return "folder"
    }
}

extension PairMode {
    /// The direction changes flow, as an SF Symbol name.
    var symbol: String {
        switch self {
        case .sync: "arrow.left.arrow.right"
        case .mirrorLeft: "arrow.right"
        case .mirrorRight: "arrow.left"
        case .backupLeft: "arrow.right.to.line.compact"
        case .backupRight: "arrow.left.to.line.compact"
        }
    }

    var title: String {
        switch self {
        case .sync: String(localized: "Sync both ways")
        case .mirrorLeft: String(localized: "Mirror A to B")
        case .mirrorRight: String(localized: "Mirror B to A")
        case .backupLeft: String(localized: "Back up A to B")
        case .backupRight: String(localized: "Back up B to A")
        }
    }

    var explanation: String {
        switch self {
        case .sync: String(localized: "Changes flow both ways. Conflicting edits wait for your decision.")
        case .mirrorLeft: String(localized: "Folder B is made identical to A. Replaced and removed files are archived for 30 days.")
        case .mirrorRight: String(localized: "Folder A is made identical to B. Replaced and removed files are archived for 30 days.")
        case .backupLeft: String(localized: "New and changed files are copied from A to B. Nothing in B is deleted.")
        case .backupRight: String(localized: "New and changed files are copied from B to A. Nothing in A is deleted.")
        }
    }
}

extension SyncDay {
    var shortName: String {
        switch self {
        case .monday: String(localized: "Mon")
        case .tuesday: String(localized: "Tue")
        case .wednesday: String(localized: "Wed")
        case .thursday: String(localized: "Thu")
        case .friday: String(localized: "Fri")
        case .saturday: String(localized: "Sat")
        case .sunday: String(localized: "Sun")
        }
    }
}

extension PairDurability {
    var title: String {
        switch self {
        case .standard: String(localized: "Standard")
        case .full: String(localized: "Survive power loss")
        }
    }

    var explanation: String {
        switch self {
        case .standard: String(localized: "Written files survive app and system crashes.")
        case .full: String(localized: "Also flushes the drive's cache. Slower: about 10–30 ms more per file.")
        }
    }
}
