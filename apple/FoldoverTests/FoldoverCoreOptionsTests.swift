import FoldoverCore
import Testing

@Test
func legacyPairOptionsKeepTargetOnlyRemoteChecks() {
    let defaults = defaultPairOptions()
    let options = LocalPairOptions(
        modificationTimes: defaults.modificationTimes, extendedAttributes: defaults.extendedAttributes,
        permissions: defaults.permissions, durability: defaults.durability, schedule: defaults.schedule,
        filters: ["*.tmp"], sizeLimit: 4096, ageLimit: 3, canary: defaults.canary,
        records: defaults.records, bandwidthLimit: 1024, reviewPolicy: defaults.reviewPolicy,
        removalProtection: defaults.removalProtection
    )
    #expect(options.remoteStats == .targets)
    #expect(options.filters == ["*.tmp"])
    #expect(options.bandwidthLimit == 1024)
}
