#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <mach-o/dyld.h>
#include <pwd.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#define LOG_LIMIT (10 * 1024 * 1024)

static void fail(const char *what) {
    fprintf(stderr, "switchboard-engine: %s: %s\n", what, strerror(errno));
    exit(1);
}

static void log_to_file(void) {
    const char *home = getenv("HOME");
    if (!home || !*home) {
        struct passwd *user = getpwuid(getuid());
        if (!user) return;
        home = user->pw_dir;
    }
    char path[PATH_MAX], old[PATH_MAX];
    snprintf(path, sizeof path, "%s/Library", home);
    mkdir(path, 0700);
    snprintf(path, sizeof path, "%s/Library/Logs", home);
    mkdir(path, 0700);
    snprintf(path, sizeof path, "%s/Library/Logs/Switchboard", home);
    mkdir(path, 0700);
    snprintf(path, sizeof path, "%s/Library/Logs/Switchboard/engine.log", home);
    snprintf(old, sizeof old, "%s.1", path);

    struct stat info;
    if (stat(path, &info) == 0 && info.st_size >= LOG_LIMIT) rename(path, old);

    int log = open(path, O_WRONLY | O_APPEND | O_CREAT, 0600);
    if (log < 0) return;
    dup2(log, STDOUT_FILENO);
    dup2(log, STDERR_FILENO);
    if (log > STDERR_FILENO) close(log);

    char stamp[32];
    time_t now = time(NULL);
    strftime(stamp, sizeof stamp, "%Y-%m-%dT%H:%M:%SZ", gmtime(&now));
    dprintf(STDERR_FILENO, "=== switchboard-engine start %s\n", stamp);
}

int main(int argc, char **argv) {
    char raw[PATH_MAX], self[PATH_MAX];
    uint32_t size = sizeof raw;
    if (_NSGetExecutablePath(raw, &size) != 0 || !realpath(raw, self)) fail("cannot find itself");

    for (int i = 0; i < 2; i++) {
        char *slash = strrchr(self, '/');
        if (slash) *slash = '\0';
    }

    char node[PATH_MAX], cli[PATH_MAX];
    snprintf(node, sizeof node, "%s/Helpers/node", self);
    snprintf(cli, sizeof cli, "%s/Resources/engine/dist/cli.js", self);

    /* Agents inherit SWITCHBOARD_SERVICE, so only serve may take over the output. */
    if (argc > 1 && strcmp(argv[1], "serve") == 0 && getenv("SWITCHBOARD_SERVICE") && !isatty(STDOUT_FILENO))
        log_to_file();

    char **args = calloc((size_t)argc + 2, sizeof *args);
    if (!args) fail("out of memory");
    args[0] = node;
    args[1] = cli;
    for (int i = 1; i < argc; i++) args[i + 1] = argv[i];

    execv(node, args);
    fail(node);
}
