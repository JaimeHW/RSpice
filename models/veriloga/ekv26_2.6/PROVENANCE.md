# EKV2.6 Provenance

Source: https://github.com/ekv26/model

Integrated into the generated RSpice Verilog-A source tree on 2026-06-25 from
commit `137e7779c66d282113ce5802843f546869cb8c05`.

License stated by upstream README and LICENSE file: Educational Community
License, Version 2.0.

RSpice integration status:

- Generated model name: `ekv_va`.
- `.model ... NMOS LEVEL=260` and `.model ... PMOS LEVEL=260` route to this
  generated model when `veriloga-builtins` are available.
- The `L`, `W`, `M`, `NS`, `AS`, `AD`, `PS`, and `PD` declarations carry the
  Xyce 7.10 EKV compatibility attributes `type="instance"` and
  `xyceAlsoModel="yes"`. These preserve Xyce's instance-override/model-card-
  fallback semantics without changing the published EKV equations.
- The intrinsic drain and source charges are routed to their physical
  terminals before `ddt`, not after: upstream integrates `QD` and `QS`, which
  belong to the effective drain and source and trade terminals with `Mode`. A
  simulator that keeps history per `ddt` operand then carries one terminal's
  charge into the other's current whenever a step or Newton iterate crosses
  `VD = VS`; on a 51-stage ring that cost 77375 Newton iterations and 966
  failed attempts over 200 ns, against the native EKV 2.6's 24339 and none.
  Each terminal draws the same current in continuous time.
