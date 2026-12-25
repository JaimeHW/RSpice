# RF process timings

[Validation](VALIDATION.md) and [reproduction steps](QUALIFICATION.md) explain the accuracy checks and host conditions. [Raw samples](evidence/paired.json) include executable identities, individual run times and working sets.

Each row has 3 fresh processes per build, alternating the execution order. All times below are wall milliseconds and include startup and file export. Peak is the largest process working set in MiB. The speed ratio divides the baseline median by the candidate median. A ratio below one means the candidate took longer. With this sample count the p95 is the maximum. Other builds ran on the host. Small differences and short cases need a controlled rerun.

| Workload | Baseline p50 | Candidate p50 | Ratio | Baseline p95 | Candidate p95 | Baseline peak | Candidate peak |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| pxf_single | 834.3 | 89.9 | 9.28x | 846.8 | 93.0 | 23.1 | 21.9 |
| pxf_many | 93.2 | 93.6 | 1.00x | 93.4 | 96.4 | 22.5 | 22.6 |
| osc0 | 267.0 | 258.8 | 1.03x | 273.5 | 261.2 | 24.8 | 25.1 |
| oscd | 259.6 | 256.6 | 1.01x | 264.7 | 259.0 | 24.7 | 25.0 |
| cross501 | 283.9 | 39.5 | 7.19x | 314.7 | 41.4 | 20.1 | 20.4 |
| none501 | 39.7 | 36.2 | 1.10x | 43.3 | 36.3 | 20.0 | 20.1 |
| cross1001 | 862.0 | 42.0 | 20.53x | 893.4 | 59.7 | 20.3 | 20.5 |
| none1001 | 40.8 | 39.6 | 1.03x | 48.6 | 40.7 | 20.4 | 20.5 |
| cross2001 | 3154.3 | 62.4 | 50.52x | 3288.0 | 74.3 | 20.9 | 21.5 |
| none2001 | 53.5 | 51.1 | 1.05x | 57.0 | 52.6 | 21.2 | 21.2 |
| fanout64 | 185.3 | 130.2 | 1.42x | 190.5 | 145.9 | 48.1 | 22.4 |
| coupled64 | 214.0 | 181.5 | 1.18x | 214.2 | 203.8 | 50.9 | 23.8 |
| fanout128 | 293.1 | 200.4 | 1.46x | 335.0 | 214.7 | 75.3 | 25.2 |
| coupled128 | 388.0 | 390.0 | 0.99x | 399.5 | 415.2 | 85.7 | 86.2 |
| fanout256 | 735.3 | 327.9 | 2.24x | 765.9 | 339.7 | 128.9 | 32.7 |
| coupled256 | 889.0 | 872.3 | 1.02x | 905.4 | 917.9 | 169.1 | 169.2 |
| fanout512 | 2329.8 | 848.8 | 2.74x | 2333.3 | 892.8 | 220.7 | 53.7 |
| coupled512 | 3309.5 | 3249.9 | 1.02x | 3326.4 | 3263.6 | 239.6 | 237.7 |
| fold1 | 42.9 | 45.3 | 0.95x | 61.9 | 48.6 | 18.1 | 18.2 |
| fold4 | 55.8 | 50.6 | 1.10x | 64.9 | 56.8 | 18.2 | 18.3 |
| fold8 | 47.0 | 39.0 | 1.20x | 50.3 | 48.0 | 18.3 | 18.4 |
| fold16 | 51.1 | 48.4 | 1.06x | 53.9 | 50.7 | 19.0 | 19.1 |
| devices4 | 62.4 | 46.3 | 1.35x | 63.2 | 70.8 | 21.0 | 21.2 |
| devices32 | 40.8 | 41.5 | 0.98x | 80.0 | 62.7 | 21.4 | 21.4 |
| va1 | 956.3 | 162.2 | 5.90x | 961.6 | 188.9 | 30.8 | 30.2 |
| va32 | 1069.8 | 200.5 | 5.34x | 1132.9 | 212.3 | 31.7 | 31.1 |
| disto | 2518.3 | 2296.6 | 1.10x | 2665.0 | 2434.3 | 22.4 | 22.4 |

The PXF pair requests one transfer and all input sidebands respectively. Cross and none use identical sweep sizes with and without crossings. Fanout and coupled vary state count. Fold varies the periodic noise sideband limit, devices varies parallel JFET count and va varies Verilog-A instances. The DISTO sweep holds F2 constant. The oscillator cases use a thermal resistor and a second flat noise term respectively. See [the generators](benchmark.py) and [kernel profiles](kernel_measurements.md).
