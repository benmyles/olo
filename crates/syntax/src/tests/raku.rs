use super::*;

/// Raku's old files share Perl's extensions, and `perl6` reads as a
/// version of `perl`: a Raku test opened as Perl is coloured wrongly
/// from its first regex on.
#[test]
fn raku_files_are_told_from_perl_ones() {
    let d = |p: &str, first: &str| detect(Path::new(p), first).map(|l| l.id);
    for name in ["bin/app.raku", "lib/App.rakumod", "t/basic.rakutest", "doc/App.rakudoc", "lib/Old.pm6", "src/Grammar.nqp"] {
        assert_eq!(d(name, ""), Some("raku"), "{name}");
    }
    for first in ["use v6;", "use v6.d;", "use Test;", "unit class App;", "#!/usr/bin/env raku", "#!/usr/bin/perl6", "=begin pod"] {
        assert_eq!(d("t/basic.t", first), Some("raku"), "{first}");
    }
    assert_eq!(d("lib/App.pm", "unit module App;"), Some("raku"));
    for first in ["", "use strict;", "use v5.36;", "use Test::More;", "#!/usr/bin/perl", "#!/usr/bin/perl5.36", "package App;"] {
        assert_eq!(d("t/basic.t", first), Some("perl"), "{first}");
    }
    assert_eq!(d("lib/App.pm", "package App;"), Some("perl"));
    assert_eq!(d("run", "#!/usr/bin/env perl6"), Some("raku"));
    assert_eq!(d("run", "#!/usr/bin/perl5.36"), Some("perl"));
    assert_eq!(by_name("perl6").map(|l| l.id), Some("raku"));
}

/// What a Raku token is depends on what came before it. A scanner that
/// loses its place colours the rest of the file as one string or regex,
/// so this reads past each construct that can do that and checks the code
/// after it.
#[test]
fn raku_keeps_its_place_through_pod_regexes_and_heredocs() {
    use Class::*;
    let source = r#"use v6.d;
unit class Greeter;

=begin pod
=head1 NAME
Greeter says hello.
=end pod

has Str $.name = 'world';

method greet(Int:D $times = 1 --> Str) {
    my @parts = <hello there>;
    my $half = $times / 2 / 4;
    return "no" if $.name ~~ / ^ \d+ $ / or $times < 1;
    my $text = qq:to/END/;
        Hello, $.name and { $times + 1 }!
        END
    return $text.trim;
}

grammar Line {
    token TOP { <word>+ % ',' }
    token word { \w+ }
}
say Greeter.new.greet(2);
"#;
    let mut h = parsed(by_name("raku").unwrap(), source);
    assert!(!h.tree.as_ref().unwrap().root_node().has_error());
    let tokens = classes(&mut h, source);
    let has = |text: &str, class: Class| tokens.iter().any(|(t, c)| t.trim() == text && *c == class);
    for (text, class) in [
        ("use", Keyword),
        ("v6.d", Number),
        ("Greeter", Type),
        // A Pod block, and the code after it.
        ("=begin pod", Keyword),
        ("NAME", Heading),
        ("Greeter says hello.", Comment),
        ("has", Keyword),
        ("Str", Type),
        ("'world'", String),
        ("greet", Function),
        ("Int:D", Type),
        // Words in angle brackets are quoted; a division is not a regex,
        // a regex is, and `<` after a term compares.
        ("<hello there>", String),
        ("2", Number),
        ("4", Number),
        ("/", String),
        ("\\d", Constant),
        ("or", Keyword),
        ("1", Number),
        // A heredoc ends at its terminator, and code goes on after it.
        ("qq:to/END/", String),
        ("Hello,", String),
        ("END", String),
        ("trim", Function),
        // A token's block is a regex; a routine's is code.
        ("grammar", Keyword),
        ("Line", Type),
        ("TOP", Function),
        ("word", Function),
        ("','", String),
        ("\\w", Constant),
        ("say", Function),
    ] {
        assert!(has(text, class), "{text:?} isn't {class:?} in {tokens:?}");
    }
    // Two regex delimiters in all: neither division opened one.
    assert_eq!(tokens.iter().filter(|(t, c)| t == "/" && *c == String).count(), 2, "{tokens:?}");
    // What is interpolated in the heredoc isn't the string's colour.
    assert!(!tokens.iter().any(|(t, c)| t.contains("$.name") && *c == String), "{tokens:?}");
}
