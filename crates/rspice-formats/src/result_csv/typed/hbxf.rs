//! Every-source PXF export: one row per source, input sideband and sweep
//! point, each with the frequencies it relates.
use super::{EncodedTypedCsv, TypedCsvSummary, csv_text};
use rspice_core::analysis::hbxf::{HbxfQuantity, HbxfResult, HbxfUnit};

pub(super) fn prepare(response: &HbxfResult) -> Option<EncodedTypedCsv> {
    response.validate().ok()?;
    let number = |value: f64| format!("{value:.17e}");
    let quantity_unit = |quantity: HbxfQuantity| match quantity {
        HbxfQuantity::Voltage => "V",
        HbxfQuantity::Current => "A",
    };
    let output = response.output.label();
    let output_unit = quantity_unit(response.output.quantity());
    let mut contents = String::from(
        "signal,unit,source,source_unit,input_sideband,output,output_unit,swept_hz,output_frequency_hz,input_frequency_hz,real,imaginary\n",
    );
    for (source_index, source) in response.sources.iter().enumerate() {
        let unit = match response.unit(source_index)? {
            HbxfUnit::Ratio => "1",
            HbxfUnit::Ohm => "Ω",
            HbxfUnit::Siemens => "S",
        };
        for (sideband_index, &sideband) in response.sidebands.iter().enumerate() {
            let signal = response.series_name(source_index, sideband_index)?;
            let inputs = response.input_frequencies_hz(sideband);
            for (point, (&swept, &output_hz)) in response
                .swept_hz
                .iter()
                .zip(&response.output_frequencies_hz)
                .enumerate()
            {
                let value = response.transfer(point, source_index, sideband_index)?;
                let fields = [
                    signal.clone(),
                    unit.to_owned(),
                    source.name.clone(),
                    quantity_unit(source.quantity).to_owned(),
                    sideband.to_string(),
                    output.clone(),
                    output_unit.to_owned(),
                    number(swept),
                    number(output_hz),
                    number(*inputs.get(point)?),
                    number(value.re),
                    number(value.im),
                ];
                contents.push_str(
                    &fields
                        .iter()
                        .map(|field| csv_text(field))
                        .collect::<Vec<_>>()
                        .join(","),
                );
                contents.push('\n');
            }
        }
    }
    Some(EncodedTypedCsv {
        contents,
        summary: TypedCsvSummary::Hbxf {
            source_count: response.sources.len(),
            sideband_count: response.sidebands.len(),
            frequency_count: response.output_frequencies_hz.len(),
        },
    })
}
