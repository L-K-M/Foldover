import Foundation

public extension LocalPairOptions {
    /// The options predating configurable SFTP stat trust used target-only checks.
    init(
        modificationTimes: MetadataSync, extendedAttributes: MetadataSync,
        permissions: MetadataSync, durability: WriteDurability, schedule: PairSchedule,
        filters: [String], sizeLimit: UInt64?, ageLimit: UInt32?, canary: Data?,
        records: FolderRecords, bandwidthLimit: UInt64?, reviewPolicy: SyncReviewPolicy,
        removalProtection: LargeRemovalProtection
    ) {
        self.init(
            modificationTimes: modificationTimes, extendedAttributes: extendedAttributes,
            permissions: permissions, durability: durability, schedule: schedule,
            filters: filters, sizeLimit: sizeLimit, ageLimit: ageLimit, canary: canary,
            records: records, bandwidthLimit: bandwidthLimit, reviewPolicy: reviewPolicy,
            removalProtection: removalProtection, remoteStats: .targets
        )
    }
}
