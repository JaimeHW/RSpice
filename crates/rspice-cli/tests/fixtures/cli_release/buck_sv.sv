// C6 pulse sequencer. The test checks the state at each tick-1 decision.
`timescale 1ps/1ps
module buck_sv(sample, limit, hs, ls);
  nettype real adc;
  input adc sample, limit;
  output logic hs, ls;
  localparam integer TICK = 31250;
  integer target, code, acc, duty, d, dfr, carry;
  initial begin
    hs = 0;
    ls = 0;
    target = 0;
    code = 0;
    acc = 0;
    duty = 0;
    d = 1;
    dfr = 0;
    carry = 0;
    forever begin
      #(TICK);
      code = sample * 512.0;
      if (code < 0) code = 0;
      if (code > 1023) code = 1023;
      target = target + 16;
      if (target > 922) target = 922;
      acc = acc + target - code;
      if (acc < 0) acc = 0;
      if (acc > 65535) acc = 65535;
      duty = acc / 64;
      dfr = dfr + duty % 16;
      carry = 0;
      if (dfr >= 16) begin
        dfr = dfr - 16;
        carry = 1;
      end
      d = duty / 16 + carry;
      if (d < 1) d = 1;
      if (d > 58) d = 58;
      if (limit > 0.5) d = 1;
      $display("BUCK %0t %0d %0d %0d %0d %0d %0d", $time, code, acc, duty, dfr, carry, d);
      #(TICK) hs = 1'b1;
      #(d * TICK) hs = 1'b0;
      #(2 * TICK) ls = 1'b1;
      #((60 - d) * TICK) ls = 1'b0;
    end
  end
endmodule
