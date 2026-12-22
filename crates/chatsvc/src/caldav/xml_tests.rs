#[cfg(test)]
mod tests {
    use super::super::xml::{parse_calendar_query, parse_multistatus};

    #[test]
    fn parses_propfind_calendar_collection() {
        let xml = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:response>
    <d:href>/calendars/joe/personal/</d:href>
    <d:propstat>
      <d:prop>
        <d:displayname>Personal</d:displayname>
        <d:resourcetype><d:collection/><c:calendar/></d:resourcetype>
        <c:supported-calendar-component-set>
          <c:comp name="VEVENT"/>
        </c:supported-calendar-component-set>
        <d:current-user-privilege-set>
          <d:privilege><d:write/></d:privilege>
        </d:current-user-privilege-set>
      </d:prop>
    </d:propstat>
  </d:response>
</d:multistatus>"#;
        let responses = parse_multistatus(xml);
        assert_eq!(responses.len(), 1);
        assert!(responses[0].resource_type_calendar);
        assert!(responses[0].supports_vevent);
        assert!(responses[0].writable);
        assert_eq!(responses[0].displayname.as_deref(), Some("Personal"));
    }

    #[test]
    fn parses_calendar_query_data() {
        let xml = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:response>
    <d:href>/calendars/joe/personal/abc.ics</d:href>
    <d:propstat>
      <d:prop>
        <d:getetag>"etag1"</d:getetag>
        <c:calendar-data>BEGIN:VCALENDAR
BEGIN:VEVENT
UID:1
SUMMARY:Hi
DTSTART:20260101T100000Z
DTEND:20260101T110000Z
END:VEVENT
END:VCALENDAR</c:calendar-data>
      </d:prop>
    </d:propstat>
  </d:response>
</d:multistatus>"#;
        let items = parse_calendar_query(xml);
        assert_eq!(items.len(), 1);
        assert!(items[0].2.contains("UID:1"));
        assert_eq!(items[0].1.as_deref(), Some("etag1"));
    }

    #[test]
    fn propfind_text_keeps_its_escaped_characters() {
        let xml = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:response>
    <d:href>/calendars/joe/r&amp;d/</d:href>
    <d:propstat>
      <d:prop>
        <d:displayname>R &amp; D &#8211; Team</d:displayname>
        <d:resourcetype><d:collection/><c:calendar/></d:resourcetype>
      </d:prop>
    </d:propstat>
  </d:response>
  <d:response>
    <d:href>/calendars/joe/blank/</d:href>
    <d:propstat>
      <d:prop>
        <d:displayname>   </d:displayname>
      </d:prop>
    </d:propstat>
  </d:response>
</d:multistatus>"#;
        let responses = parse_multistatus(xml);
        assert_eq!(responses.len(), 2);
        assert_eq!(responses[0].href, "/calendars/joe/r&d/");
        assert_eq!(
            responses[0].displayname.as_deref(),
            Some("R & D \u{2013} Team")
        );
        assert_eq!(responses[1].displayname, None);
    }

    #[test]
    fn calendar_data_keeps_line_breaks_sent_as_character_references() {
        let xml = "<?xml version=\"1.0\"?>\n\
<d:multistatus xmlns:d=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:caldav\">\n\
  <d:response>\n\
    <d:href>/calendars/joe/personal/abc.ics</d:href>\n\
    <d:propstat>\n\
      <d:prop>\n\
        <d:getetag>&quot;etag1&quot;</d:getetag>\n\
        <c:calendar-data>BEGIN:VCALENDAR&#13;\nBEGIN:VEVENT&#13;\nUID:1&#13;\n\
SUMMARY:Q&amp;A &lt;team&gt;&#13;\nEND:VEVENT&#13;\nEND:VCALENDAR&#13;\n</c:calendar-data>\n\
      </d:prop>\n\
    </d:propstat>\n\
  </d:response>\n\
</d:multistatus>";
        let items = parse_calendar_query(xml);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].1.as_deref(), Some("etag1"));
        // As with quick-xml 0.37: the written line feed at the end is trimmed, the `&#13;` stays.
        assert_eq!(
            items[0].2,
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:1\r\nSUMMARY:Q&A <team>\r\nEND:VEVENT\r\nEND:VCALENDAR\r"
        );
    }

    #[test]
    fn calendar_data_keeps_literal_line_breaks() {
        let xml = "<d:multistatus xmlns:d=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:caldav\">\
<d:response><d:href>/calendars/joe/personal/abc.ics</d:href><d:propstat><d:prop>\
<d:getetag>\"etag1\"</d:getetag>\
<c:calendar-data>BEGIN:VCALENDAR\r\nSUMMARY:Q&amp;A\r\nEND:VCALENDAR\r\n</c:calendar-data>\
</d:prop></d:propstat></d:response></d:multistatus>";
        let items = parse_calendar_query(xml);
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].2,
            "BEGIN:VCALENDAR\r\nSUMMARY:Q&A\r\nEND:VCALENDAR"
        );
    }

    #[test]
    fn a_comment_inside_a_text_keeps_the_whole_text() {
        let xml = r#"<d:multistatus xmlns:d="DAV:">
  <d:response><d:href>/calendars/<!-- x -->team/</d:href><d:propstat><d:prop>
    <d:displayname>Team<!-- x --> A<?pi y?>B</d:displayname>
  </d:prop></d:propstat></d:response>
</d:multistatus>"#;
        let responses = parse_multistatus(xml);
        assert_eq!(responses[0].href, "/calendars/team/");
        assert_eq!(responses[0].displayname.as_deref(), Some("Team AB"));
    }

    #[test]
    fn whitespace_written_as_a_reference_is_kept() {
        let xml = r#"<d:multistatus xmlns:d="DAV:">
  <d:response><d:href>/a/</d:href><d:propstat><d:prop>
    <d:displayname>  &#32;Name&#32;  </d:displayname>
  </d:prop></d:propstat></d:response>
  <d:response><d:href>/b/</d:href><d:propstat><d:prop>
    <d:displayname>&#32;</d:displayname>
  </d:prop></d:propstat></d:response>
</d:multistatus>"#;
        let responses = parse_multistatus(xml);
        assert_eq!(responses[0].displayname.as_deref(), Some(" Name "));
        assert_eq!(responses[1].displayname.as_deref(), Some(" "));
    }

    #[test]
    fn a_bare_ampersand_or_unknown_entity_keeps_the_text_and_the_responses_after_it() {
        let xml = r#"<d:multistatus xmlns:d="DAV:">
  <d:response><d:href>/a/</d:href><d:propstat><d:prop>
    <d:displayname>R & D</d:displayname>
  </d:prop></d:propstat></d:response>
  <d:response><d:href>/b/</d:href><d:propstat><d:prop>
    <d:displayname>A&nbsp;B</d:displayname>
  </d:prop></d:propstat></d:response>
  <d:response><d:href>/c/</d:href><d:propstat><d:prop>
    <d:displayname>Third</d:displayname>
  </d:prop></d:propstat></d:response>
</d:multistatus>"#;
        let responses = parse_multistatus(xml);
        let names: Vec<Option<&str>> = responses
            .iter()
            .map(|response| response.displayname.as_deref())
            .collect();
        assert_eq!(names, [Some("R & D"), Some("A&nbsp;B"), Some("Third")]);
    }
}
