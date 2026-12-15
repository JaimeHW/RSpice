`timescale 1ns/1ps
`include "types.svh"
module doubler(x, y);
  import p::*;
  input rnet x;
  output rnet y;
  assign y = 2.0 * x;
endmodule
