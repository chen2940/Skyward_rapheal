#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <signal.h>
#include <sound/asound.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/prctl.h>
#include <unistd.h>
#include <tinyalsa/asoundlib.h>

struct snd_node;
void snd_utils_close_dev_node(struct snd_node *node) {
    (void)node;
}

static volatile sig_atomic_t stopping;

static void stop_playback(int signal_number) {
    (void)signal_number;
    stopping = 1;
}

struct route_control {
    const char *name;
    const char *choice;
    struct mixer_ctl *ctl;
    long previous[2];
    int wanted;
};

static struct route_control speaker_route[] = {
    { .name = "TFA Profile", .choice = "speaker" },
    { .name = "QUAT_MI2S_RX Channels", .choice = "Two" },
    { .name = "QUAT_MI2S_RX Format", .choice = "S24_LE" },
    { .name = "QUAT_MI2S_RX SampleRate", .choice = "KHZ_48" },
    { .name = "QUAT_MI2S_RX Audio Mixer MultiMedia1", .wanted = 1 },
};

#define ROUTE_COUNT (sizeof(speaker_route) / sizeof(speaker_route[0]))

static int has_line(const char *path, const char *expected) {
    char value[96];
    FILE *file = fopen(path, "r");
    if (!file) return 0;
    int found = 0;
    while (!found && fgets(value, sizeof(value), file)) {
        value[strcspn(value, "\r\n")] = '\0';
        found = !strcmp(value, expected);
    }
    fclose(file);
    return found;
}

static int describe_route(struct mixer *mixer) {
    for (size_t index = 0; index < ROUTE_COUNT; index++) {
        struct route_control *entry = &speaker_route[index];
        entry->ctl = mixer_get_ctl_by_name(mixer, entry->name);
        if (!entry->ctl || mixer_ctl_get_num_values(entry->ctl) != (entry->choice ? 1u : 2u)) return -1;
        enum mixer_ctl_type type = mixer_ctl_get_type(entry->ctl);
        if (entry->choice) {
            if (type != MIXER_CTL_TYPE_ENUM) return -1;
            entry->previous[0] = mixer_ctl_get_value(entry->ctl, 0);
            unsigned int count = mixer_ctl_get_num_enums(entry->ctl);
            unsigned int choice;
            for (choice = 0; choice < count; choice++) {
                const char *name = mixer_ctl_get_enum_string(entry->ctl, choice);
                if (name && !strcmp(name, entry->choice)) break;
            }
            if (choice == count || (unsigned long)entry->previous[0] >= count) return -1;
            entry->wanted = (int)choice;
        } else if (type != MIXER_CTL_TYPE_BOOL || mixer_ctl_get_array(entry->ctl, entry->previous, 2)) {
            return -1;
        }
    }
    return 0;
}

static int set_route(const struct route_control *entry, int restore) {
    if (entry->choice) {
        if (entry->previous[0] == entry->wanted) return 0;
        return mixer_ctl_set_value(entry->ctl, 0, restore ? (int)entry->previous[0] : entry->wanted);
    }
    const long enabled[2] = { entry->wanted, entry->wanted };
    return mixer_ctl_set_array(entry->ctl, restore ? entry->previous : enabled, 2);
}

static struct mixer *find_speaker(unsigned int *card) {
    for (unsigned int retry = 0; retry < 40 && !stopping; retry++) {
        for (unsigned int index = 0; index < 32; index++) {
            char path[64];
            snprintf(path, sizeof(path), "/proc/asound/card%u/id", index);
            if (!has_line(path, "sm8150tavilsndc")) continue;
            snprintf(path, sizeof(path), "/dev/snd/pcmC%uD0p", index);
            if (access(path, R_OK | W_OK)) continue;
            struct mixer *mixer = mixer_open(index);
            if (!mixer) continue;
            if (describe_route(mixer) == 0) {
                *card = index;
                return mixer;
            }
            mixer_close(mixer);
        }
        usleep(100000);
    }
    return NULL;
}

static int parse_index(const char *value, unsigned int *parsed) {
    char *end = NULL;
    errno = 0;
    unsigned long index = strtoul(value, &end, 10);
    if (errno || end == value || *end || index > 255) return -1;
    *parsed = (unsigned int)index;
    return 0;
}

static void report_position(struct pcm *stream, uint64_t written, int drained) {
    const long delay = drained ? 0 : pcm_get_delay(stream);
    const uint64_t pending = delay < 0 ? pcm_get_buffer_size(stream) : (uint64_t)delay;
    const uint64_t played = written > pending ? written - pending : 0;
    const uint64_t milliseconds = played / 48;
    const uint32_t position = milliseconds > UINT32_MAX ? UINT32_MAX : (uint32_t)milliseconds;
    (void)write(STDOUT_FILENO, &position, sizeof(position));
}

int main(int argc, char **argv) {
    unsigned int card = 0, device = 0;
    const int speaker = argc >= 2 && !strcmp(argv[1], "raphael-speaker");
    const int required = speaker ? 2 : 3;
    const int sync = argc == required + 2 && !strcmp(argv[required + 1], "sync");
    if ((argc != required && argc != required + 1 && !sync) ||
        (!speaker && (parse_index(argv[1], &card) || parse_index(argv[2], &device)))) return 2;
    const int progress = argc > required;
    unsigned int volume = 100;
    if (progress && (parse_index(argv[required], &volume) || volume > 100)) return 2;
    struct sigaction action = { .sa_handler = stop_playback };
    if (sigemptyset(&action.sa_mask) || sigaction(SIGTERM, &action, NULL) || signal(SIGPIPE, SIG_IGN) == SIG_ERR) return 2;
    struct mixer *mixer = NULL;
    size_t applied = 0;
    int adsp = -1;
    int result = 0;
    struct pcm *stream = NULL;
    if (speaker) {
        if (!has_line("/proc/device-tree/model", "RAPHAEL") ||
            (access("/etc/firmware/adsp.mdt", R_OK) && access("/firmware/image/adsp.mdt", R_OK))) return 6;
        adsp = open("/dev/subsys_adsp", O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
        if (adsp < 0) return 6;
        if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) || setgroups(0, NULL) ||
            setgid(1005) || setuid(65534)) {
            result = 6;
            goto done;
        }
        mixer = find_speaker(&card);
        if (!mixer) {
            result = 7;
            goto done;
        }
        for (size_t index = 0; index < ROUTE_COUNT && !stopping; index++) {
            struct route_control *entry = &speaker_route[index];
            applied = index + 1;
            if (set_route(entry, 0)) {
                result = 8;
                goto done;
            }
        }
    }
    const struct pcm_config config = {
        .channels = 2, .rate = 48000, .period_size = speaker ? 960 : 512, .period_count = 4,
        .format = PCM_FORMAT_S16_LE, .start_threshold = speaker ? 960 : 0,
    };
    if (stopping) goto done;
    stream = pcm_open(card, device, PCM_OUT | (speaker ? PCM_MMAP : 0), &config);
    if (!stream || !pcm_is_ready(stream)) {
        result = 3;
        goto done;
    }
    int16_t data[1920];
    size_t count;
    uint64_t written = 0, next_report = 0;
    const int divisor = speaker ? 800 : 100;
    while (!stopping && (count = fread(data, sizeof(data[0]) * 2, config.period_size, stdin)) > 0) {
        if (stopping) break;
        const size_t input_frames = count;
        if (speaker || volume != 100) {
            for (size_t index = 0; index < count * 2; index++) data[index] = data[index] * (int)volume / divisor;
        }
        if (speaker) {
            if (count < config.period_size) {
                memset(data + count * 2, 0, (config.period_size - count) * 2 * sizeof(data[0]));
                count = config.period_size;
            }
        }
        if (pcm_writei(stream, data, (unsigned int)count) != (int)count) {
            if (stopping) break;
            fprintf(stderr, "PCM write: %s\n", pcm_get_error(stream));
            result = 4;
            break;
        }
        written += input_frames;
        if (progress && written >= next_report) {
            report_position(stream, written, 0);
            next_report = written + (sync ? 4800 : 24000);
        }
    }
    if (!stopping && !result && (ferror(stdin) || !written)) result = 5;
    if (!stopping && !result && ioctl(pcm_get_poll_fd(stream), SNDRV_PCM_IOCTL_DRAIN)) {
        fprintf(stderr, "PCM drain: %s\n", strerror(errno));
        result = 4;
    }
    if (progress && written) report_position(stream, written, !stopping && !result);

done:
    if (stream) pcm_close(stream);
    while (applied) {
        const struct route_control *entry = &speaker_route[--applied];
        if (set_route(entry, 1)) result = 8;
    }
    if (mixer) mixer_close(mixer);
    if (adsp >= 0) close(adsp);
    return result;
}
