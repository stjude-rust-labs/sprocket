version 1.4

task use_fallback {
  requirements {
    container: ["this-does-not-exist.invalid/fake:latest", "ubuntu:focal"]
  }

  command <<<
    . /etc/os-release
    echo "$VERSION_CODENAME"
  >>>

  output {
    String codename = read_string(stdout())
  }
}

workflow container_fallback {
  call use_fallback

  output {
    String codename = use_fallback.codename
  }
}
