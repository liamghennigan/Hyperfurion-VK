/* macOS WebSocket client for the xAI speech socket.
   The authorization value is handed to Network.framework and never copied
   into an error string. */
#include <Network/Network.h>
#include <dispatch/dispatch.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

struct HfMsg {
    uint8_t *data;
    int len;
    int text;
    struct HfMsg *next;
};

struct HfWs {
    nw_connection_t conn;
    dispatch_queue_t queue;
    dispatch_semaphore_t wake;
    dispatch_semaphore_t finished;
    pthread_mutex_t lock;
    struct HfMsg *head;
    struct HfMsg *tail;
    uint8_t *acc;
    size_t acc_len;
    size_t acc_cap;
    char *auth;
    char err[160];
    int ready;
    int failed;
    int closed;
    int pumping;
};

void hf_ws_close(struct HfWs *ws);

static void set_err(struct HfWs *ws, const char *msg) {
    snprintf(ws->err, sizeof(ws->err), "%s", msg);
}

static void enqueue(struct HfWs *ws, uint8_t *data, int len, int text) {
    struct HfMsg *msg = calloc(1, sizeof(*msg));
    if (msg == NULL) {
        free(data);
        set_err(ws, "out of memory");
        ws->failed = 1;
        return;
    }
    msg->data = data;
    msg->len = len;
    msg->text = text;
    if (ws->tail == NULL) {
        ws->head = msg;
    } else {
        ws->tail->next = msg;
    }
    ws->tail = msg;
}

static void note_failure(struct HfWs *ws, const char *msg) {
    pthread_mutex_lock(&ws->lock);
    if (!ws->failed) {
        set_err(ws, msg);
        ws->failed = 1;
    }
    pthread_mutex_unlock(&ws->lock);
    dispatch_semaphore_signal(ws->wake);
}

static void pump(struct HfWs *ws);

static void on_message(struct HfWs *ws, dispatch_data_t content, nw_content_context_t context,
                       bool is_complete, nw_error_t error) {
    if (ws->closed) {
        return;
    }
    if (error != NULL) {
        note_failure(ws, "speech connection failed");
        return;
    }
    if (content != NULL) {
        size_t size = dispatch_data_get_size(content);
        if (ws->acc_len + size > 1024 * 1024) {
            note_failure(ws, "speech message too large");
            return;
        }
        if (ws->acc_len + size > ws->acc_cap) {
            size_t cap = ws->acc_cap == 0 ? 4096 : ws->acc_cap;
            while (cap < ws->acc_len + size) {
                cap *= 2;
            }
            uint8_t *grown = realloc(ws->acc, cap);
            if (grown == NULL) {
                note_failure(ws, "out of memory");
                return;
            }
            ws->acc = grown;
            ws->acc_cap = cap;
        }
        dispatch_data_apply(content, ^bool(dispatch_data_t region, size_t offset, const void *buffer, size_t len) {
            (void)region;
            memcpy(ws->acc + ws->acc_len + offset, buffer, len);
            return true;
        });
        ws->acc_len += size;
    }
    if (!is_complete) {
        pump(ws);
        return;
    }
    int text = 0;
    int ignore = 0;
    int closed = 0;
    if (context != NULL) {
        nw_protocol_definition_t def = nw_protocol_copy_ws_definition();
        nw_protocol_metadata_t meta = nw_content_context_copy_protocol_metadata(context, def);
        if (meta != NULL && nw_protocol_metadata_is_ws(meta)) {
            nw_ws_opcode_t op = nw_ws_metadata_get_opcode(meta);
            if (op == nw_ws_opcode_text) {
                text = 1;
            } else if (op == nw_ws_opcode_ping || op == nw_ws_opcode_pong || op == nw_ws_opcode_cont) {
                ignore = 1;
            } else if (op == nw_ws_opcode_close) {
                closed = 1;
            }
        }
        if (meta != NULL) {
            nw_release(meta);
        }
        nw_release(def);
    }
    pthread_mutex_lock(&ws->lock);
    if (!ignore && !closed && ws->acc_len > 0) {
        uint8_t *owned = malloc(ws->acc_len);
        if (owned == NULL) {
            set_err(ws, "out of memory");
            ws->failed = 1;
        } else {
            memcpy(owned, ws->acc, ws->acc_len);
            if (!text) {
                size_t i = 0;
                while (i < ws->acc_len && (ws->acc[i] == ' ' || ws->acc[i] == '\n' || ws->acc[i] == '\r' || ws->acc[i] == '\t')) {
                    i++;
                }
                if (i < ws->acc_len && ws->acc[i] == '{') {
                    text = 1;
                }
            }
            enqueue(ws, owned, (int)ws->acc_len, text);
        }
    }
    if (closed) {
        set_err(ws, "speech connection closed");
        ws->failed = 1;
    }
    ws->acc_len = 0;
    pthread_mutex_unlock(&ws->lock);
    dispatch_semaphore_signal(ws->wake);
    if (!ws->closed && !closed) {
        pump(ws);
    }
}

static void pump(struct HfWs *ws) {
    nw_connection_receive_message(ws->conn, ^(dispatch_data_t content, nw_content_context_t context, bool is_complete, nw_error_t error) {
        on_message(ws, content, context, is_complete, error);
    });
}

struct HfWs *hf_ws_connect(const char *url, const char *authorization, char *err, size_t err_len) {
    if (url == NULL || authorization == NULL) {
        if (err != NULL && err_len > 0) {
            snprintf(err, err_len, "speech address is missing");
        }
        return NULL;
    }
    struct HfWs *ws = calloc(1, sizeof(*ws));
    if (ws == NULL) {
        if (err != NULL && err_len > 0) {
            snprintf(err, err_len, "out of memory");
        }
        return NULL;
    }
    pthread_mutex_init(&ws->lock, NULL);
    ws->wake = dispatch_semaphore_create(0);
    ws->finished = dispatch_semaphore_create(0);
    ws->auth = strdup(authorization);
    if (ws->wake == NULL || ws->finished == NULL || ws->auth == NULL) {
        if (err != NULL && err_len > 0) {
            snprintf(err, err_len, "out of memory");
        }
        free(ws->auth);
        free(ws);
        return NULL;
    }
    nw_endpoint_t endpoint = nw_endpoint_create_url(url);
    nw_parameters_t params = nw_parameters_create_secure_tcp(
        NW_PARAMETERS_DEFAULT_CONFIGURATION, NW_PARAMETERS_DEFAULT_CONFIGURATION);
    nw_protocol_stack_t stack = nw_parameters_copy_default_protocol_stack(params);
    nw_protocol_options_t options = nw_ws_create_options(nw_ws_version_13);
    nw_ws_options_add_additional_header(options, "Authorization", ws->auth);
    nw_ws_options_set_auto_reply_ping(options, true);
    nw_ws_options_set_maximum_message_size(options, 1024 * 1024);
    nw_protocol_stack_prepend_application_protocol(stack, options);
    nw_release(options);
    nw_release(stack);
    ws->conn = nw_connection_create(endpoint, params);
    nw_release(endpoint);
    nw_release(params);
    ws->queue = dispatch_queue_create("hyperfurion.dictation.speech", DISPATCH_QUEUE_SERIAL);
    nw_connection_set_queue(ws->conn, ws->queue);
    dispatch_semaphore_t ready = dispatch_semaphore_create(0);
    nw_connection_set_state_changed_handler(ws->conn, ^(nw_connection_state_t state, nw_error_t error) {
        (void)error;
        if (state == nw_connection_state_ready) {
            pthread_mutex_lock(&ws->lock);
            ws->ready = 1;
            pthread_mutex_unlock(&ws->lock);
            if (!ws->pumping) {
                ws->pumping = 1;
                pump(ws);
            }
            dispatch_semaphore_signal(ready);
        } else if (state == nw_connection_state_failed) {
            note_failure(ws, "could not connect to xAI speech");
            dispatch_semaphore_signal(ready);
        } else if (state == nw_connection_state_cancelled) {
            dispatch_semaphore_signal(ws->finished);
        }
    });
    nw_connection_start(ws->conn);
    dispatch_semaphore_wait(ready, dispatch_time(DISPATCH_TIME_NOW, 8 * NSEC_PER_SEC));
    dispatch_release(ready);
    pthread_mutex_lock(&ws->lock);
    int ok = ws->ready && !ws->failed;
    if (!ok && ws->err[0] == '\0') {
        set_err(ws, "timed out connecting to xAI speech");
    }
    if (err != NULL && err_len > 0) {
        snprintf(err, err_len, "%s", ok ? "" : ws->err);
    }
    pthread_mutex_unlock(&ws->lock);
    if (!ok) {
        hf_ws_close(ws);
        return NULL;
    }
    return ws;
}

int hf_ws_send(struct HfWs *ws, const void *bytes, int len, int text) {
    if (ws == NULL || ws->closed || bytes == NULL || len < 0) {
        return -1;
    }
    void *copy = malloc((size_t)len);
    if (copy == NULL) {
        return -1;
    }
    memcpy(copy, bytes, (size_t)len);
    dispatch_data_t data = dispatch_data_create(copy, (size_t)len, NULL, DISPATCH_DATA_DESTRUCTOR_FREE);
    nw_protocol_metadata_t meta = nw_ws_create_metadata(text ? nw_ws_opcode_text : nw_ws_opcode_binary);
    nw_content_context_t context = nw_content_context_create(text ? "text" : "binary");
    nw_content_context_set_metadata_for_protocol(context, meta);
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block int failed = 0;
    nw_connection_send(ws->conn, data, context, true, ^(nw_error_t error) {
        if (error != NULL) {
            failed = 1;
        }
        dispatch_semaphore_signal(done);
    });
    dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC));
    dispatch_release(done);
    nw_release(data);
    nw_release(meta);
    nw_release(context);
    if (failed) {
        note_failure(ws, "could not send audio to xAI speech");
        return -1;
    }
    return 0;
}

int hf_ws_recv(struct HfWs *ws, void *buf, int cap, int *text, int timeout_ms) {
    if (text != NULL) {
        *text = 0;
    }
    if (ws == NULL || buf == NULL || cap <= 0) {
        return -1;
    }
    dispatch_time_t deadline = dispatch_time(DISPATCH_TIME_NOW, (int64_t)timeout_ms * NSEC_PER_MSEC);
    for (;;) {
        pthread_mutex_lock(&ws->lock);
        struct HfMsg *msg = ws->head;
        if (msg != NULL) {
            ws->head = msg->next;
            if (ws->head == NULL) {
                ws->tail = NULL;
            }
            pthread_mutex_unlock(&ws->lock);
            int n = msg->len;
            if (n > cap) {
                free(msg->data);
                free(msg);
                note_failure(ws, "speech message too large");
                return -1;
            }
            memcpy(buf, msg->data, (size_t)n);
            if (text != NULL) {
                *text = msg->text;
            }
            free(msg->data);
            free(msg);
            return n;
        }
        int failed = ws->failed;
        pthread_mutex_unlock(&ws->lock);
        if (failed) {
            return -1;
        }
        if (dispatch_semaphore_wait(ws->wake, deadline) != 0) {
            return 0;
        }
    }
}

const char *hf_ws_last_error(struct HfWs *ws) {
    if (ws == NULL || ws->err[0] == '\0') {
        return "speech connection failed";
    }
    return ws->err;
}

void hf_ws_close(struct HfWs *ws) {
    if (ws == NULL) {
        return;
    }
    ws->closed = 1;
    if (ws->conn != NULL) {
        nw_connection_cancel(ws->conn);
        if (dispatch_semaphore_wait(ws->finished, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)) != 0) {
            return;
        }
        nw_release(ws->conn);
        ws->conn = NULL;
    }
    pthread_mutex_lock(&ws->lock);
    struct HfMsg *msg = ws->head;
    ws->head = NULL;
    ws->tail = NULL;
    pthread_mutex_unlock(&ws->lock);
    while (msg != NULL) {
        struct HfMsg *next = msg->next;
        free(msg->data);
        free(msg);
        msg = next;
    }
    free(ws->acc);
    if (ws->auth != NULL) {
        memset(ws->auth, 0, strlen(ws->auth));
        free(ws->auth);
    }
    if (ws->wake != NULL) {
        dispatch_release(ws->wake);
    }
    if (ws->finished != NULL) {
        dispatch_release(ws->finished);
    }
    if (ws->queue != NULL) {
        dispatch_release(ws->queue);
    }
    pthread_mutex_destroy(&ws->lock);
    free(ws);
}
