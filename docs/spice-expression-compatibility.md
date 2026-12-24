# SPICE expression compatibility

An operator is read when its source expression is parsed. For example,
`3^2` can denote a power or a Boolean operation. Equivalent expressions
use the same simulation machinery after parsing. This page covers SPICE
expressions only. Verilog and Verilog-A have their own operator rules.

## Measured reference values

The following values came from local Windows batch runs on 24 December
2026. The DC probe used a 3 V input. The values for G are the voltage
across its 1 ohm load. All columns report volts.

| Simulator | .param 3^2 | B caret | E VALUE caret | G VALUE caret | B ** | .param pwr(-2,2) | B pwr(-2,2) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| ngspice 46 | 9 | 9 | 9 | 9 | 9 | 4 | -4 |
| XyceNF 7.10.0 | 0 | 0 | 0 | 0 | 9 | 4 | 4 |
| LTspice 26.1.1 | 0 | 0 | 9 | 9 | 9 | 4 | 4 |
| QSPICE64 build Oct 27 2026 09:06:44 | 9 | 9 | 9 | 9 | 9 | 4 | 4 |

A second probe gave the same answer in a parameter and a B voltage
source for each expression below. The natural logarithm of 100 is
approximately 4.605170186.

| Simulator | `2**3**2` | `-3**2` | `log(100)` |
| --- | ---: | ---: | ---: |
| ngspice 46 | 64 | -9 | ln(100) |
| XyceNF 7.10.0 | 512 | -9 | 2 |
| LTspice 26.1.1 | 512 | 9 | ln(100) |
| QSPICE64 build Oct 27 2026 09:06:44 | 512 | 9 | ln(100) |

The tool version for QSPICE64 comes from the `Command` field of its
ASCII raw file. The LTspice and QSPICE profiles have partial support.
The results below cover specific input expressions.

## Reproduce the DC probe

Save the following as `operators.cir`. The node names in table order are
`p`, `b`, `e`, `g`, `pow`, `q`, and `mag`.

```spice
* operator matrix
.param pc={3^2} pp={pwr(-2,2)}
Vp p 0 {pc}
Vq q 0 {pp}
Vx x 0 3
B1 b 0 V={V(x)^2}
E1 e 0 VALUE={V(x)^2}
G1 0 g VALUE={V(x)^2}
Rg g 0 1
B2 pow 0 V={V(x)**2}
B3 mag 0 V={pwr(-2,2)}
.op
.end
```

For XyceNF, replace `.op` with the following three lines so that Xyce
writes a single row to `operators.cir.prn`.

```spice
Vdum dum 0 0
.dc Vdum 0 0 1
.print dc V(p) V(b) V(e) V(g) V(pow) V(q) V(mag)
```

Run each command in a separate scratch directory containing its own copy
of the deck. This keeps the simulators' output files separate. The
commands assume the corresponding executable is on the search path.

```text
ngspice_con -b operators.cir
Xyce operators.cir
LTspice -b -ascii operators.cir
QSPICE64 operators.cir -ascii -r operators.raw
```

For the second probe, keep the title and analysis lines and replace the
circuit body with these lines. The parameters use double-letter names
because QSPICE64 reserves `K` for Boltzmann's constant.

```spice
.param zz={2**3**2} nn={-3**2} ll={log(100)}
Vzz zz 0 {zz}
Vnn nn 0 {nn}
Vll ll 0 {ll}
B1 b 0 V={2**3**2}
B2 c 0 V={-3**2}
B3 d 0 V={log(100)}
```

Use `.print dc V(zz) V(nn) V(ll) V(b) V(c) V(d)` for the second Xyce run.

## RSpice interpretation

Use the original `.op` deck for RSpice.

```text
rspice --isolated run operators.cir --no-store --spice-dialect ngspice -f csv -o ng.csv
rspice --isolated run operators.cir --no-store --spice-dialect xyce -f csv -o xy.csv
```

Use the same file to check the two partial profiles.

```text
rspice --isolated run operators.cir --no-store --spice-dialect ltspice -f csv -o lt.csv
rspice --isolated run operators.cir --no-store --spice-dialect qspice -f csv -o qs.csv
```

* Native and ngspice expressions retain caret power. In ngspice,
  parameter `pwr` raises the magnitude to the exponent, while behavioral
  `pwr` restores the sign of the base.
* Xyce caret compares the positive real parts of the operands by XOR.
  Thus `-1^0` is 0 and `1e-25^0` is 1. Comparisons bind more tightly
  than XOR. Logical `~` binds below XOR but above `&` and `|`, which
  share a level. XyceNF gave 0 for `~0+1`, 1 for `~(-1)^0` and 0
  for `~0&0`. The Xyce 7.10 source locations are
  `UtilityPKG/ExpressionSrc/ExpressionParser.yxx`, `astcomp.h` and
  `ast.h` under `src/`.
* LTspice caret in a parameter or B source uses a threshold of
  **at least 0.5**. Both a literal 0.5 and a probe at 0.5 V gave 1
  when XORed with zero. `!` and `~` both gave 1 at 0.25 and 0 at
  0.5. The binary Boolean operators share a level. The measured
  `1|0^1` gives 0 in LTspice and 1 in Xyce. E/G VALUE uses power.
  LTspice behavioral `pwr(-2,3)` gave 8 and `pwr(-4,0.5)` gave 2.
* QSPICE reads both `^` and `**` as right-associative powers. A unary
  minus binds first. Both `2^-3^2` and `2**-3**2` gave 512. In parameters
  and B sources, `pwr(-2,3)` gave 8 and `pwr(-2,0.5)` gave the square
  root of 2. Use `.options rspice_dialect=qspice` to select this grammar
  inside a file. A legacy `rspice_source=qspice` setting alone keeps
  the surrounding expression grammar.
* For portable powers, write `**` and parenthesize the operands and
  groups. Use `ln` or `log10` to specify the base.

## QSPICE signed inputs

The following operating-point deck checks a negative input and two
dynamic spellings of a square. The reference gave 9 V at both square
outputs, 27 V at `mag`, −27 V at `cube`, and approximately 1.73205 V
at `root`. Changing `Vx` to +3 V keeps both squares at 9 V.

```spice
* QSPICE power probe
Vx in 0 -3
B1 square 0 V={-V(in)**2}
B2 caret 0 V={-V(in)^2}
B3 mag 0 V={pwr(V(in),3)}
B4 cube 0 V={V(in)^3}
B5 root 0 V={pwr(V(in),0.5)}
.op
.end
```

## Regression checks and limits

The first command exercises parser, parameter, function, VM and
derivative tests. The last two check measurement parameters and the
native behavioral kernels. The kernel test drives a 250 mV bias and
unit AC input. A square has 62.5 mV DC output and gain 0.5. The XOR
cases have zero small-signal gain at that bias.

```text
cargo test --locked -p rspice-core-netlist --lib
cargo test --locked -p rspice-core --lib measurement_parameters_read_operators_in_their_deck_grammar
cargo test --locked -p rspice-core --features veriloga-native --lib dialect_operators_match_in_dc_and_ac_with_and_without_kernels
```

These examples qualify the listed card contexts and real scalar cases.
They leave complex Boolean values, nonfinite inputs, every combination
of nested library overrides and saved-result replay unqualified. The
rational Laplace parser separately accepts both power spellings. This
matrix does not establish simulator equivalence for Laplace transfer
functions. XyceNF rejects `!0` in the batch probe. RSpice also accepts
`!` for compatibility with existing expressions.
