// Sampled Thevenin sources. Positive injected current enters the node.
// An inactive entry is open. Invalid input invalidates the entire result.
package sources;
  typedef struct {real voltage, resistance, injected; logic active; bit invalid;} source_t;
  function automatic source_t combine(input source_t d[]);
    real g, a, v, r;
    logic [63:0] vb, rb, ib;
    bit invalid;
    g=0.0;
    a=0.0;
    invalid=0;
    foreach (d[i]) begin
      if (d[i].invalid) invalid=1;
      if (d[i].active === 1'b1) begin
        vb=$realtobits(d[i].voltage);
        rb=$realtobits(d[i].resistance);
        ib=$realtobits(d[i].injected);
        if (vb[62:52]==11'h7ff || rb[62:52]==11'h7ff || ib[62:52]==11'h7ff ||
            d[i].resistance <= 0.0) invalid=1;
        else begin
          g=g+1.0/d[i].resistance;
          a=a+d[i].voltage/d[i].resistance+d[i].injected;
        end
      end
      else if (d[i].active !== 1'b0) invalid=1;
    end
    v=0.0;
    r=0.0;
    if (g>0.0 && !invalid) begin
      v=a/g;
      r=1.0/g;
      vb=$realtobits(v);
      rb=$realtobits(r);
      if (vb[62:52]==11'h7ff || rb[62:52]==11'h7ff || r<=0.0) invalid=1;
    end
    if (invalid) combine='{0.0,0.0,0.0,1'b0,1'b1};
    else combine='{v,r,0.0,g>0.0,1'b0};
  endfunction
  nettype source_t branch_t with combine;
  nettype real sample_t;
endpackage
