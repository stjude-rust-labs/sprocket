version 1.2

workflow placeholder_unrelated_error {
  input {
    Int? opt = None
  }

  Array[Int] a = [1, 2, 3]

  output {
    String s = "~{select_first([opt, 5]) + a[10]}"
  }
}
