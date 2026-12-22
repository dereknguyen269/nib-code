pub(super) const LOCAL_IMAGES_CSP: &str = "default-src 'none'; img-src file: data:; style-src 'unsafe-inline'; form-action 'none'; base-uri 'none'";
pub(super) const REMOTE_IMAGES_CSP: &str = "default-src 'none'; img-src file: data: https:; style-src 'unsafe-inline'; form-action 'none'; base-uri 'none'";

pub(super) fn allow_internal_navigation(
    url: &str,
    link: bool,
    same_page: bool,
    expected_base: Option<&str>,
) -> bool {
    if link {
        return same_page;
    }
    // Only Nib's generated HTML load (with a local file base URL) and
    // fragment navigation belong in the embedded preview. HTTP(S), data,
    // JavaScript, and custom schemes never navigate the embedded web view.
    same_page
        || url == "about:blank"
        || expected_base.is_some_and(|base| url == base && base.starts_with("file:"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_policy_blocks_network_and_does_not_enable_scripts() {
        assert!(LOCAL_IMAGES_CSP.contains("img-src file: data:;"));
        assert!(!LOCAL_IMAGES_CSP.contains("https:"));
        assert!(REMOTE_IMAGES_CSP.contains("img-src file: data: https:;"));
        for policy in [LOCAL_IMAGES_CSP, REMOTE_IMAGES_CSP] {
            assert!(policy.contains("default-src 'none'"));
            assert!(policy.contains("form-action 'none'"));
            assert!(policy.contains("base-uri 'none'"));
            assert!(!policy.contains("script-src"));
        }
    }

    #[test]
    fn navigation_does_not_follow_external_documents() {
        for href in [
            "https://example.com",
            "http://localhost",
            "javascript:alert(1)",
            "data:text/html,test",
            "myapp:open",
        ] {
            assert!(!allow_internal_navigation(href, false, false, None));
            assert!(!allow_internal_navigation(href, true, false, None));
        }
        assert!(allow_internal_navigation("about:blank", false, false, None));
        assert!(allow_internal_navigation(
            "file:///project/",
            false,
            false,
            Some("file:///project/")
        ));
        assert!(allow_internal_navigation(
            "file:///project/#head",
            true,
            true,
            Some("file:///project/")
        ));
        assert!(!allow_internal_navigation(
            "file:///other/",
            true,
            false,
            Some("file:///project/")
        ));
        assert!(!allow_internal_navigation(
            "file:///other/",
            false,
            false,
            Some("file:///project/")
        ));
    }
}
