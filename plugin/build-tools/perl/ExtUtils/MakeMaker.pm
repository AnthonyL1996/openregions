package ExtUtils::MakeMaker;
# Only what IPC::Cmd::can_run asks for.
package MM;
sub maybe_command { my ($self, $f) = @_; for ('', '.exe', '.com', '.bat') { return "$f$_" if -f "$f$_" } return }
1;
