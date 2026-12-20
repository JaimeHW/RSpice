module selftest;
  reg stimulus;
  wire result;
  integer expected;
  passthrough dut(stimulus, result);
  initial begin
    stimulus = 0;
    expected = `EXPECTED;
    if ($value$plusargs("EXPECT=%d", expected))
      $display("expect=%0d", expected);
    #(1:2:3) stimulus = 1;
    #1;
    $display("at=%0t random=%0d", $time, $random);
    if (result !== expected) $error("expected %0d got %0d", expected, result);
    else $display("PASS");
    $finish(0);
  end
endmodule
