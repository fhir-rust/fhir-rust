//! Utility code for this crate.

/// Given a string, return its first word.
///
/// This implementation does a split on non-alphanumeric characters.
///
/// Example:
///
/// ```
/// use fhir::util::first_word;
/// assert_eq!(first_word("alfa"), "alfa");
/// assert_eq!(first_word("alfa bravo"), "alfa");
/// assert_eq!(first_word("alfa bravo charlie"), "alfa");
/// ```
#[must_use]
pub fn first_word(s: &str) -> &str {
    s.split(|c: char| !c.is_alphanumeric()).next().unwrap_or("")
}

#[cfg(test)]
mod test_first_word {
    use super::*;
    #[test]
    fn test() {
        assert_eq!(first_word("alfa"), "alfa");
        assert_eq!(first_word("alfa bravo"), "alfa");
        assert_eq!(first_word("alfa bravo charlie"), "alfa");
        assert_eq!(first_word(""), "");
    }
}

/// Given a string, return its last word.
///
/// This implementation does a split on non-alphanumeric characters.
///
/// Example:
///
/// ```
/// use fhir::util::last_word;
/// assert_eq!(last_word("alfa"), "alfa");
/// assert_eq!(last_word("alfa bravo"), "bravo");
/// assert_eq!(last_word("alfa bravo charlie"), "charlie");
/// ```
#[must_use]
pub fn last_word(s: &str) -> &str {
    s.rsplit(|c: char| !c.is_alphanumeric())
        .next()
        .unwrap_or("")
}

#[cfg(test)]
mod test_last_word {
    use super::*;
    #[test]
    fn test_last_word() {
        assert_eq!(last_word("alfa"), "alfa");
        assert_eq!(last_word("alfa bravo"), "bravo");
        assert_eq!(last_word("alfa bravo charlie"), "charlie");
        assert_eq!(last_word(""), "");
    }
}

/// The resource type a request URL addresses, as `Bundle.entry.request.url`
/// writes it: relative or a full address, with an id, a version or a search.
///
/// ```
/// use fhir::util::resource_type_in_url;
/// assert_eq!(resource_type_in_url("Patient/123"), "Patient");
/// assert_eq!(resource_type_in_url("Patient?identifier=http://example.org|1"), "Patient");
/// assert_eq!(resource_type_in_url("http://example.org/fhir/Patient/123"), "Patient");
/// ```
#[must_use]
pub fn resource_type_in_url(url: &str) -> &str {
    // Cut the query off first: a search value may hold slashes.
    let end = url.find(['?', '#']).unwrap_or(url.len());
    let (path, rest) = url.split_at(end);
    let mut segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if let Some(history) = segments.iter().position(|s| *s == "_history") {
        segments.truncate(history);
    }
    match segments.as_slice() {
        // `[type]?[search]` ends in the type; `[type]/[id]` in the id.
        [.., kind, _id] if !rest.starts_with('?') => kind,
        [.., last] => last,
        [] => "",
    }
}

#[cfg(test)]
mod test_resource_type_in_url {
    use super::*;

    #[test]
    fn every_form_of_address() {
        for url in [
            "Patient",
            "Patient/1",
            "Patient/1#a",
            "Patient/1/_history/2",
            "Patient?identifier=a/b?c",
            "http://example.org/fhir/Patient/1",
            "http://example.org/fhir/Patient?_id=1",
        ] {
            assert_eq!(resource_type_in_url(url), "Patient", "{url}");
        }
        assert_eq!(resource_type_in_url(""), "");
    }
}
