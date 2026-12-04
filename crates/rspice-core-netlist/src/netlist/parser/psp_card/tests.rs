use crate::netlist::{AnalysisCommand, FreqVariation, Netlist, PspCard, PspCarrier};

fn card(line: &str) -> Result<PspCard, String> {
    let deck = format!("psp\nR1 a 0 50\n{line}\n.end\n");
    let netlist = Netlist::parse(&deck).map_err(|error| error.to_string())?;
    match netlist.analyses.as_slice() {
        [AnalysisCommand::Psp(card)] => Ok(card.as_ref().clone()),
        other => panic!("expected one periodic scattering card, found {other:?}"),
    }
}

#[test]
fn a_periodic_scattering_card_reads_back_as_the_card_it_writes() {
    for line in [
        ".PSP LIN 3 1 2MEG",
        ".PSP DEC 5 1k 1MEG PORTS=(2,1) MAXSIDEBAND=3 FROM=PSS",
        ".HBSP OCT 2 8 32 MAXSIDEBAND=0 RELTOL=1e-6 ABSTOL=1e-15",
        ".hbsp lin 4 1k 4k ports=(1) from=hb",
        ".PSP LIN 1 10k 10k MAXSIDEBAND=2 DONOISE=YES NOISEIN=1 NOISEOUT=2 NOISEINSIDEBAND=1 \
         NOISEOUTSIDEBAND=0 IMAGESIDEBAND=-1 TREF=300 TUNUSED=0",
        ".HBSP LIN 1 10k 10k DONOISE=YES NOISEIN=2 NOISEOUT=1 TUNUSED=PORTS",
        ".PSP LIN 1 10k 10k DONOISE=NO",
    ] {
        let parsed = card(line).unwrap();
        let written = parsed.to_spice();
        assert_eq!(card(&written).unwrap(), parsed, "{line} wrote {written}");
    }
    let parsed = card(".PSP DEC 5 1k 1MEG PORTS=(2,1) MAXSIDEBAND=3").unwrap();
    assert_eq!(parsed.carrier, PspCarrier::Shooting);
    assert_eq!(parsed.ports, [2, 1]);
    assert_eq!(parsed.max_sideband, 3);
    assert_eq!(parsed.sweep.variation, FreqVariation::Dec);
    let default = card(".HBSP LIN 1 1k 1k").unwrap();
    assert_eq!(default.carrier, PspCarrier::HarmonicBalance);
    assert!(default.ports.is_empty());
    assert_eq!(default.max_sideband, PspCard::DEFAULT_MAX_SIDEBAND);
    assert_eq!(default.reltol, PspCard::DEFAULT_RELTOL);
    assert_eq!(default.abstol, PspCard::DEFAULT_ABSTOL);
    assert_eq!(default.donoise, None);
    assert_eq!(default.noise_input_port, None);

    let noisy = card(
        ".PSP LIN 1 10k 10k MAXSIDEBAND=2 DONOISE=YES NOISEIN=1 NOISEOUT=2 \
         NOISEINSIDEBAND=1 IMAGESIDEBAND=-1 TREF=300 TUNUSED=PORTS",
    )
    .unwrap();
    assert_eq!(noisy.donoise, Some(true));
    assert_eq!(
        (noisy.noise_input_port, noisy.noise_output_port),
        (Some(1), Some(2))
    );
    assert_eq!(
        (
            noisy.noise_input_sideband,
            noisy.noise_output_sideband,
            noisy.image_sideband
        ),
        (Some(1), None, Some(-1))
    );
    assert_eq!(noisy.reference_temperature, Some(300.0));
    assert_eq!(noisy.unused_temperature, None);
    assert_eq!(noisy.unused_at_ports, Some(true));
}

#[test]
fn a_periodic_scattering_card_refuses_what_it_cannot_run_with_what_to_change() {
    for (line, expected) in [
        (
            ".PSP LIN 1 1 1 PORTS=(1,1)",
            "port 1 is listed twice in PORTS=",
        ),
        (".PSP LIN 1 1 1 FROM=HB", "FROM"),
        (".HBSP LIN 1 1 1 FROM=PSS", "FROM"),
        (".PSP LIN 1 1 1 MAXSIDEBAND=-1", "MAXSIDEBAND"),
        (".HBSP LIN 1 1 1 RELTOL=0", "RELTOL"),
        (".PSP LIN 1 1 1 LATTICES=ALL", "LATTICES"),
        (".PSP LIN 1 1 1 MAXSIDEBAND=2 MAXSIDEBAND=3", "MAXSIDEBAND"),
        (
            ".PSP LIN 1 1 1 DONOISE=YES NOISEIN=1 NOISEOUT=2 TUNUSED=0 TUNUSED=PORTS",
            "TUNUSED= is given twice, as a temperature and as PORTS; give one",
        ),
        (
            ".HBSP LIN 1 1 1 DONOISE=YES NOISEIN=1",
            "noise parameters are read between the channels NOISEIN= and NOISEOUT= name; give \
             both",
        ),
        (
            ".PSP LIN 1 1 1 DONOISE=YES TREF=300",
            "noise parameters are read between the channels NOISEIN= and NOISEOUT= name",
        ),
        (".PSP LIN 1 1 1 TREF=0 NOISEIN=1 NOISEOUT=2", "TREF"),
        (".HBSP LIN 1 1 1 DONOISE=MAYBE", "DONOISE"),
    ] {
        let error = card(line).expect_err(line);
        assert!(error.contains(expected), "{line}: {error}");
        let directive = if line.starts_with(".PSP") {
            ".PSP"
        } else {
            ".HBSP"
        };
        assert!(error.contains(directive), "{line}: {error}");
    }
}
