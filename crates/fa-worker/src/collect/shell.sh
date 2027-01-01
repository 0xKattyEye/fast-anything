# Sourced by the profiled bash before its script: every command is traced with its time and stack.
if [ -n "${FA_TRACE:-}" ]; then
  exec 9>>"$FA_TRACE"
  BASH_XTRACEFD=9
  # time, process, its last background job, file, line, functions, the lines they were called at
  PS4=$'+\tfa\t${EPOCHREALTIME}\t${BASHPID}\t${!-}\t${BASH_SOURCE}\t${LINENO}\t${FUNCNAME[@]}\t${BASH_LINENO[@]}\t'
  unset BASH_ENV
  # marks when the last command ended
  trap ': fa_end' EXIT
  set -x
fi
