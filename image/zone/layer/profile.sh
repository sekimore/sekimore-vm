# Linked as /etc/profile.d/zz-sekimore.sh by init. The /etc/profile of Debian and of Alpine sets
# PATH anew, so a login shell (ssh, sekimore-vm shell, bash -lc as VS Code asks for the environment)
# would not find what the image's ENV has on it. What the shell was started with comes first again,
# then what the files of the image added.
_svm_path=$(/opt/sekimore/libexec/busybox tr '\n\0' ' \n' < /proc/$$/environ 2>/dev/null | /opt/sekimore/libexec/busybox sed -n 's/^PATH=//p')
if [ -n "$_svm_path" ]; then
  _svm_more=$PATH:
  while [ -n "$_svm_more" ]; do
    _svm_dir=${_svm_more%%:*} _svm_more=${_svm_more#*:}
    case :$_svm_path: in *:"$_svm_dir":*) ;; *) [ -z "$_svm_dir" ] || _svm_path=$_svm_path:$_svm_dir ;; esac
  done
  export PATH="$_svm_path"
fi
unset _svm_path _svm_more _svm_dir
