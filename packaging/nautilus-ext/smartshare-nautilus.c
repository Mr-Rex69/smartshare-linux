/*
 * Native GNOME Files (libnautilus-extension-4) right-click menu provider for SmartShare.
 * Adds "Send to <Device> (SmartShare)" directly in the top-level file/folder context menu.
 */

#include <nautilus-extension.h>
#include <gio/gio.h>
#include <glib.h>
#include <string.h>

typedef struct {
    char *device_id;
    char *name;
} SmartShareDevice;

static void free_device(gpointer data) {
    SmartShareDevice *dev = (SmartShareDevice *)data;
    if (!dev) return;
    g_free(dev->device_id);
    g_free(dev->name);
    g_free(dev);
}

static char *extract_json_string(const char *start, const char *end, const char *key) {
    g_autofree char *needle = g_strdup_printf("\"%s\":\"", key);
    const char *p = g_strstr_len(start, (gssize)(end - start), needle);
    if (!p) return NULL;
    p += strlen(needle);
    GString *out = g_string_new(NULL);
    while (p < end && *p != '"') {
        if (*p == '\\' && (p + 1) < end) {
            p++;
        }
        g_string_append_c(out, *p++);
    }
    return g_string_free(out, FALSE);
}

static GList *query_paired_devices(void) {
    g_autoptr(GError) err = NULL;
    g_autoptr(GDBusConnection) bus = g_bus_get_sync(G_BUS_TYPE_SESSION, NULL, &err);
    if (!bus) return NULL;

    g_autoptr(GVariant) res = g_dbus_connection_call_sync(
        bus,
        "org.smartshare.Daemon1",
        "/org/smartshare/Daemon1",
        "org.smartshare.Daemon1",
        "ListPairedDevices",
        NULL,
        G_VARIANT_TYPE("(s)"),
        G_DBUS_CALL_FLAGS_NO_AUTO_START,
        350,
        NULL,
        &err);
    if (!res) return NULL;

    const char *json = NULL;
    g_variant_get(res, "(&s)", &json);
    if (!json || !*json) return NULL;

    GList *list = NULL;
    const char *cur = json;
    while ((cur = strchr(cur, '{')) != NULL) {
        const char *obj_end = strchr(cur, '}');
        if (!obj_end) break;
        char *id = extract_json_string(cur, obj_end, "device_id");
        char *name = extract_json_string(cur, obj_end, "name");
        if (id && *id) {
            SmartShareDevice *d = g_new0(SmartShareDevice, 1);
            d->device_id = id;
            d->name = (name && *name) ? name : g_strdup(id);
            list = g_list_append(list, d);
        } else {
            g_free(id);
            g_free(name);
        }
        cur = obj_end + 1;
    }
    return list;
}

static void on_send_activate(NautilusMenuItem *item, gpointer user_data) {
    (void)user_data;
    GPtrArray *paths = (GPtrArray *)g_object_get_data(G_OBJECT(item), "smartshare-paths");
    const char *dev_id = (const char *)g_object_get_data(G_OBJECT(item), "smartshare-device-id");
    if (!paths || paths->len == 0) return;

    g_autofree char *helper = g_build_filename(
        g_get_home_dir(), ".local", "bin", "smartshare-send-to-device", NULL);
    const char *exe = g_file_test(helper, G_FILE_TEST_IS_EXECUTABLE)
        ? helper
        : "smartshare-send-to-device";

    GPtrArray *argv = g_ptr_array_new();
    g_ptr_array_add(argv, (gpointer)exe);
    if (dev_id && *dev_id) {
        g_ptr_array_add(argv, "--device");
        g_ptr_array_add(argv, (gpointer)dev_id);
    }
    for (guint i = 0; i < paths->len; i++) {
        g_ptr_array_add(argv, g_ptr_array_index(paths, i));
    }
    g_ptr_array_add(argv, NULL);

    g_spawn_async(
        NULL,
        (char **)argv->pdata,
        NULL,
        G_SPAWN_SEARCH_PATH,
        NULL,
        NULL,
        NULL,
        NULL);
    g_ptr_array_free(argv, TRUE);
}

static GPtrArray *collect_local_paths(GList *files) {
    GPtrArray *paths = g_ptr_array_new_with_free_func(g_free);
    for (GList *l = files; l != NULL; l = l->next) {
        NautilusFileInfo *fi = NAUTILUS_FILE_INFO(l->data);
        g_autofree char *scheme = nautilus_file_info_get_uri_scheme(fi);
        if (g_strcmp0(scheme, "file") != 0) {
            g_ptr_array_unref(paths);
            return NULL;
        }
        g_autofree char *uri = nautilus_file_info_get_uri(fi);
        char *path = uri ? g_filename_from_uri(uri, NULL, NULL) : NULL;
        if (path) {
            g_ptr_array_add(paths, path);
        }
    }
    if (paths->len == 0) {
        g_ptr_array_unref(paths);
        return NULL;
    }
    return paths;
}

#define SMARTSHARE_TYPE_MENU_EXT (smartshare_menu_ext_get_type())
G_DECLARE_FINAL_TYPE(SmartShareMenuExt, smartshare_menu_ext, SMARTSHARE, MENU_EXT, GObject)

struct _SmartShareMenuExt {
    GObject parent_instance;
};

static void menu_provider_iface_init(NautilusMenuProviderInterface *iface);

G_DEFINE_DYNAMIC_TYPE_EXTENDED(
    SmartShareMenuExt,
    smartshare_menu_ext,
    G_TYPE_OBJECT,
    0,
    G_IMPLEMENT_INTERFACE_DYNAMIC(NAUTILUS_TYPE_MENU_PROVIDER, menu_provider_iface_init))

static NautilusMenuItem *make_send_item(
    const char *id_suffix,
    const char *label,
    const char *tip,
    const char *dev_id,
    GPtrArray *paths) {
    g_autofree char *item_name = g_strdup_printf("SmartShareMenuExt::%s", id_suffix);
    NautilusMenuItem *item = nautilus_menu_item_new(item_name, label, tip, "network-wireless");
    g_object_set_data_full(
        G_OBJECT(item), "smartshare-paths", g_ptr_array_ref(paths), (GDestroyNotify)g_ptr_array_unref);
    if (dev_id && *dev_id) {
        g_object_set_data_full(
            G_OBJECT(item), "smartshare-device-id", g_strdup(dev_id), g_free);
    }
    g_signal_connect(item, "activate", G_CALLBACK(on_send_activate), NULL);
    return item;
}

static GList *smartshare_get_file_items(NautilusMenuProvider *provider, GList *files) {
    (void)provider;
    g_autoptr(GPtrArray) paths = collect_local_paths(files);
    if (!paths) return NULL;

    GList *devices = query_paired_devices();
    GList *items = NULL;

    if (devices && !devices->next) {
        SmartShareDevice *d = (SmartShareDevice *)devices->data;
        g_autofree char *label = g_strdup_printf("Send to %s (SmartShare)", d->name);
        NautilusMenuItem *item = make_send_item(
            d->device_id, label, "Send selected items over local Wi-Fi via SmartShare", d->device_id, paths);
        items = g_list_append(items, item);
    } else if (devices) {
        NautilusMenuItem *root = nautilus_menu_item_new(
            "SmartShareMenuExt::Root",
            "Send to Device (SmartShare)",
            "Send selected items to a paired SmartShare device",
            "network-wireless");
        NautilusMenu *sub = nautilus_menu_new();
        nautilus_menu_item_set_submenu(root, sub);
        for (GList *l = devices; l != NULL; l = l->next) {
            SmartShareDevice *d = (SmartShareDevice *)l->data;
            NautilusMenuItem *child = make_send_item(
                d->device_id, d->name, "Send via SmartShare", d->device_id, paths);
            nautilus_menu_append_item(sub, child);
            g_object_unref(child);
        }
        g_object_unref(sub);
        items = g_list_append(items, root);
    } else {
        NautilusMenuItem *item = make_send_item(
            "Auto",
            "Send to Device (SmartShare)",
            "Send selected items to your paired SmartShare device",
            NULL,
            paths);
        items = g_list_append(items, item);
    }

    g_list_free_full(devices, free_device);
    return items;
}

static void menu_provider_iface_init(NautilusMenuProviderInterface *iface) {
    iface->get_file_items = smartshare_get_file_items;
}

static void smartshare_menu_ext_init(SmartShareMenuExt *self) {
    (void)self;
}

static void smartshare_menu_ext_class_init(SmartShareMenuExtClass *klass) {
    (void)klass;
}

static void smartshare_menu_ext_class_finalize(SmartShareMenuExtClass *klass) {
    (void)klass;
}

static GType provider_types[1];

void nautilus_module_initialize(GTypeModule *module) {
    smartshare_menu_ext_register_type(module);
    provider_types[0] = SMARTSHARE_TYPE_MENU_EXT;
}

void nautilus_module_shutdown(void) {
}

void nautilus_module_list_types(const GType **types, int *num_types) {
    *types = provider_types;
    *num_types = 1;
}
