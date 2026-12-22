//! Generated Verilog-A models: feature shards, routing and runtime.

#[cfg(feature = "veriloga-model-ekv-va")]
#[path = "../common/log_capture.rs"]
mod log_capture;

#[cfg(feature = "veriloga-model-angelov-gan")]
mod angelov_transient;
mod compact_model_routing;
#[cfg(feature = "veriloga-model-ekv-va")]
mod ekv26_best_levels;
#[cfg(feature = "veriloga-model-ekv-va")]
mod ekv26_level260;
#[cfg(feature = "veriloga-model-ekv3-rf")]
mod ekv3_level301;
#[cfg(feature = "veriloga-model-bsimsoi-va")]
mod generated_bsimsoi461_routing;
mod generated_bundle_manifest_eol;
#[cfg(feature = "veriloga-model-juncap200")]
mod generated_charge;
#[cfg(any(
    feature = "veriloga-model-diode-cmc",
    feature = "veriloga-model-vbic13"
))]
mod generated_checkpoint;
#[cfg(any(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-ekv-va",
    feature = "veriloga-model-bjt504va",
    feature = "veriloga-model-angelov-gan",
    feature = "veriloga-model-pspnqs102va"
))]
mod generated_envelope;
#[cfg(feature = "veriloga-builtins-base")]
mod generated_hb;
#[cfg(feature = "veriloga-model-angelov-gan")]
mod generated_multiplicity;
#[cfg(feature = "veriloga-builtins-base")]
mod generated_veriloga_feature_shards;
mod generated_veriloga_runtime;
