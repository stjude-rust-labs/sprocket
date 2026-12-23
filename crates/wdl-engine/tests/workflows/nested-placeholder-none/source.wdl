version 1.4

workflow nested_placeholder_none {
  input {
    String? x
  }

  output {
    String s = "~{"~{"foo" + x!}" + "bar"}"
  }
}