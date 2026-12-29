// Linux test subprocess only. Count synced regular files, then fail the
// requested directory publication and every subsequent sync in that child.
#include <errno.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

int fsync(int fd) {
    static unsigned files, directories, failed;
    struct stat st;
    if (fstat(fd, &st) < 0) return -1;
    if (S_ISREG(st.st_mode)) {
        ++files;
        directories = 0;
    }
    if (failed || (S_ISDIR(st.st_mode) && files == strtoul(getenv("BOX_FILE_NUMBER"), NULL, 10)
        && ++directories >= strtoul(getenv("BOX_DIR_NUMBER"), NULL, 10))) {
        failed = 1;
        errno = EIO;
        return -1;
    }
    return syscall(SYS_fsync, fd);
}
