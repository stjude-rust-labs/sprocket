## This is a test of a Cromwell-style `disks` value in a WDL 1.0 document.
version 1.0

task test {
  input {
    String disks
  }

  command <<<
    echo "hello"
  >>>

  output {
    String message = read_string(stdout())
  }

  runtime {
    docker: "ubuntu:22.04"
    disks: disks
  }
}
