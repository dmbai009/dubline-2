#[test]
fn dev15_audit_release_channels() -> Result<()> {
    for (current, tag, expected) in [
        ("2.0.0-dev.15", "v2.0.0-rc.1", true),
        ("2.0.0-rc.1", "v2.0.0", true),
        ("2.0.0-rc.1", "v2.0.0-dev.16", false),
        ("2.0.0", "v2.0.1-rc.1", false),
        ("2.0.0", "v2.0.1", true),
    ] {
        let list = serde_json::json!([{"tag_name": tag, "prerelease": tag.contains('-'), "draft":false, "assets":[]}]);
        assert_eq!(
            newest_release(&list, current)?.is_some(),
            expected,
            "API {current} {tag}"
        );
        let feed = format!("<entry><id>release/{tag}</id></entry>");
        assert_eq!(
            newest_feed_tag(&feed, current).is_some(),
            expected,
            "feed {current} {tag}"
        );
    }
    Ok(())
}
