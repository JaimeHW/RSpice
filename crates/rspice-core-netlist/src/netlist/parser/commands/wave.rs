//! LTspice's `.WAVE <file> <bits> <rate> <signal>...` (see
//! [`crate::netlist::wave_file`]).

use super::super::analysis_card_scan::at_card_end;
use super::super::command_parsers::{quoted_path_lexeme, take_authored_initcond_token};
use super::super::stream::TokenStream;
use super::{expect_value, skip_commas};
use crate::io::deck_file::DeckFile;
use crate::netlist::lexer::TokenKind;
use crate::netlist::wave_file::{WAVE_BITS, WAVE_MAX_CHANNELS, wave_file_name};
use crate::netlist::{NetlistSourceLocation, ParamContext, ParseError, WaveFile};

fn syntax(line: usize, message: impl Into<String>) -> ParseError {
    ParseError::Syntax {
        line,
        message: message.into(),
    }
}

pub(super) fn parse_wave_command(
    stream: &mut TokenStream,
    line: usize,
    params: &ParamContext,
    origin: &NetlistSourceLocation,
) -> Result<WaveFile, ParseError> {
    skip_commas(stream);
    let missing = || syntax(line, ".WAVE needs the name of the file it writes");
    if at_card_end(stream) {
        return Err(missing());
    }
    let name = match &stream.peek().kind {
        TokenKind::Expression(text) => {
            let text = text.clone();
            stream.advance();
            wave_file_name(&text, params).map_err(|error| {
                syntax(
                    line,
                    format!(".WAVE {{{text}}} does not evaluate to a file name: {error}"),
                )
            })?
        }
        _ => quoted_path_lexeme(stream)
            .or_else(|| take_authored_initcond_token(stream))
            .ok_or_else(missing)?,
    };
    let file = DeckFile::new(&name).map_err(|refusal| {
        syntax(
            line,
            format!(".WAVE cannot write {name}, because {refusal}."),
        )
    })?;

    skip_commas(stream);
    if at_card_end(stream) {
        return Err(syntax(
            line,
            format!(".WAVE {file} needs the number of bits a sample, from 1 to 32"),
        ));
    }
    let bits = expect_value(stream, line, params)?;
    let bits = match bits.trunc() {
        whole if whole >= f64::from(*WAVE_BITS.start()) && whole <= f64::from(*WAVE_BITS.end()) => {
            whole as u16
        }
        _ => {
            return Err(syntax(
                line,
                format!(".WAVE {file}: the number of bits a sample, {bits}, is not from 1 to 32"),
            ));
        }
    };

    skip_commas(stream);
    if at_card_end(stream) {
        return Err(syntax(
            line,
            format!(".WAVE {file} needs its sample rate, from 1 to 4294967295 Hz"),
        ));
    }
    let rate = expect_value(stream, line, params)?;
    let sample_rate = match rate.round() {
        whole if (1.0..=f64::from(u32::MAX)).contains(&whole) => whole as u32,
        _ => {
            return Err(syntax(
                line,
                format!(".WAVE {file}: the sample rate, {rate} Hz, is not from 1 to 4294967295 Hz"),
            ));
        }
    };

    let channels = signals(stream);
    if channels.is_empty() {
        return Err(syntax(
            line,
            format!(".WAVE {file} names no signal to write"),
        ));
    }
    if channels.len() > WAVE_MAX_CHANNELS {
        return Err(syntax(
            line,
            format!(
                ".WAVE {file} names {} signals, and a WAV file holds at most {WAVE_MAX_CHANNELS} \
                 channels",
                channels.len()
            ),
        ));
    }
    Ok(WaveFile {
        file,
        bits,
        sample_rate,
        channels,
        origin: origin.clone(),
    })
}

/// The card's signals, one per channel: each a `{...}` expression, or the
/// tokens written together up to the next blank or comma outside brackets,
/// so `V(a, b)` is one signal.
fn signals(stream: &mut TokenStream) -> Vec<String> {
    let mut signals = Vec::new();
    loop {
        skip_commas(stream);
        if at_card_end(stream) {
            return signals;
        }
        if let TokenKind::Expression(text) = &stream.peek().kind {
            signals.push(text.trim().to_owned());
            stream.advance();
            continue;
        }
        let first = stream.peek().clone();
        let mut text = String::new();
        let mut depth = 0usize;
        let mut end = first.span.start;
        loop {
            let next = stream.peek();
            if matches!(next.kind, TokenKind::Newline | TokenKind::Eof) {
                break;
            }
            let together = next.span.line == first.span.line && next.span.start == end;
            if depth == 0
                && !text.is_empty()
                && (!together || matches!(next.kind, TokenKind::Comma))
            {
                break;
            }
            if !text.is_empty() && !together {
                text.push(' ');
            }
            match next.kind {
                TokenKind::LParen => depth += 1,
                TokenKind::RParen => depth = depth.saturating_sub(1),
                _ => {}
            }
            text.push_str(&next.lexeme);
            end = next.span.end;
            stream.advance();
        }
        signals.push(text);
    }
}

#[cfg(test)]
mod tests {
    use crate::netlist::Netlist;

    fn parse(deck: &str) -> Result<Netlist, String> {
        Netlist::parse(&format!(
            "* wave\nV1 a 0 1\nR1 a 0 1k\n{deck}\n.tran 1m\n.end\n"
        ))
        .map_err(|error| error.to_string())
    }

    #[test]
    fn a_wave_card_names_its_file_depth_rate_and_channels() {
        let netlist = parse(
            ".param r=2.5k\n.wave {\"sx\"+r+\".wav\"} 7.6 1.5 V(a) V(a, 0) I(R1),{V(a)*2} Ib(Q1)",
        )
        .expect("the card parses");
        let [wave] = netlist.wave_files.as_slice() else {
            panic!("{:?}", netlist.wave_files)
        };
        assert_eq!(wave.file.as_str(), "sx2500.wav");
        assert_eq!(wave.bits, 7);
        assert_eq!(wave.sample_rate, 2);
        assert_eq!(
            wave.channels,
            ["V(a)", "V(a, 0)", "I(R1)", "V(a)*2", "Ib(Q1)"]
        );

        let netlist = parse(".wave .\\ring.wav 8 {2*50} V(a)").expect("a bare name parses");
        assert_eq!(netlist.wave_files[0].file.as_str(), "ring.wav");
        assert_eq!(netlist.wave_files[0].sample_rate, 100);
        let netlist = parse(".wave \"sub/i.wav\" 32 4294967295 V(a)").expect("a quoted name");
        assert_eq!(netlist.wave_files[0].file.as_str(), "sub/i.wav");
        assert_eq!(netlist.wave_files[0].sample_rate, u32::MAX);
    }

    #[test]
    fn a_wave_card_out_of_range_is_refused_naming_the_field() {
        for (card, field) in [
            (
                ".wave out.wav 0 100 V(a)",
                "the number of bits a sample, 0,",
            ),
            (
                ".wave out.wav 33 100 V(a)",
                "the number of bits a sample, 33,",
            ),
            (".wave out.wav 8 0 V(a)", "the sample rate, 0 Hz,"),
            (
                ".wave out.wav 8 4294967296 V(a)",
                "the sample rate, 4294967296 Hz,",
            ),
            (".wave out.wav 8 -100 V(a)", "the sample rate, -100 Hz,"),
            (".wave out.wav 8 100", "names no signal"),
            (".wave out.wav 8", "needs its sample rate"),
            (".wave out.wav", "needs the number of bits"),
            (".wave", "needs the name of the file"),
            (".wave C:\\output.wav 8 100 V(a)", "it is an absolute path"),
            (".wave ../up.wav 8 100 V(a)", "it leaves the deck's folder"),
        ] {
            let error = parse(card).expect_err(card);
            assert!(error.contains(field), "{card}: {error}");
        }
        let many = format!(".wave out.wav 8 100{}", " V(a)".repeat(65536));
        let error = parse(&many).expect_err("65536 channels");
        assert!(error.contains("names 65536 signals"), "{error}");
        let error = parse(".subckt s a\n.wave out.wav 8 100 V(a)\n.ends").expect_err("subckt");
        assert!(error.contains("inside a .SUBCKT body"), "{error}");
    }
}
