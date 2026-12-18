//! Netlist workflow tests.

/// Format writes each continuation line `+ ` and its words, and sets the
/// `name=value` pairs of a card's continuation lines in columns; the title,
/// comments and an inline comment stay as written, and a Spectre line,
/// which `+` does not continue, too.
#[test]
fn format_aligns_continuation_lines_and_their_parameter_columns() {
    let deck = "  amp  title  \r\n\
                * a comment   kept\r\n\
                M1 d g 0 0 nch\r\n\
                +W=10u   L=180n\r\n\
                +   nf=2 m=1\r\n\
                R1 a b 1k\r\n\
                +    tc1=0  ; first order\r\n\
                +\r\n\
                .end";
    assert_eq!(
        super::formatted_deck_text(deck, false, true),
        "  amp  title  \r\n\
         * a comment   kept\r\n\
         M1 d g 0 0 nch\r\n\
         + W=10u L=180n\r\n\
         + nf=2  m=1\r\n\
         R1 a b 1k\r\n\
         + tc1=0  ; first order\r\n\
         +\r\n\
         .end\r\n"
    );
    let spectre = "spectre deck\nr1 (a b) resistor r=1k \\\n+   tc1=0\n";
    assert_eq!(super::formatted_deck_text(spectre, true, true), spectre);
    let switched = "deck\nsimulator lang=spectre\n+  x=1\nsimulator lang=spice\n+  y=2\n";
    assert_eq!(
        super::formatted_deck_text(switched, false, true),
        "deck\nsimulator lang=spectre\n+  x=1\nsimulator lang=spice\n+ y=2\n"
    );
}

#[test]
fn deterministic_netlist_format_preserves_line_ending_policy() {
    assert_eq!(
        super::normalize_owned_netlist_whitespace("deck  \r\nR1 1 0 1k\t\r\n.end", true),
        "deck  \r\nR1 1 0 1k\r\n.end\r\n"
    );
    assert_eq!(
        super::normalize_owned_netlist_whitespace("deck\n.end\n", true),
        "deck\n.end\n"
    );
}

/// An include has no title: its first line is a card, which Format writes
/// as it writes every other, where a deck's first line is kept as written.
#[test]
fn format_writes_an_includes_first_line_as_a_card() {
    let include = "R1 a b 1k   \nR2 b 0 2k  \n";
    assert_eq!(
        super::formatted_deck_text(include, false, false),
        "R1 a b 1k\nR2 b 0 2k\n"
    );
    assert_eq!(
        super::formatted_deck_text(include, false, true),
        "R1 a b 1k   \nR2 b 0 2k\n",
        "a deck's first line is its title"
    );
}
