version 1.2

task placeholder_unrelated_error {
  input {
    Int? opt = None
  }

  Array[Int] a = [1, 2, 3]

  command <<<
    echo "threads=[~{select_first([opt, 5]) + a[10]}]"
  >>>

  output {
    String o = read_string(stdout())
  }
}
