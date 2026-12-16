/*
 * A minimal pntOS host in C.
 *
 * Loads a Rust plugin library, checks the API versions, initialises the
 * transport plugin with the mediator below, and prints every message it
 * sends. Building this with a real C compiler is what actually tests the
 * layouts, calling convention and reference counting.
 */

#include <dlfcn.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <pntos.h>

/*
 * Call a logging plugin's log_fmt with a real va_list, which Rust can't make.
 *
 * No NULL check: log_fmt is non-nullable, and checking would hide a missing
 * function.
 */
static void log_fmt_call(PntosLoggingPlugin* logger, PntosLoggingLevel level,
                         const char* fmt, ...)
{
	va_list args;
	va_start(args, fmt);
	logger->log_fmt(logger, PNTOS_TRANSPORT_PLUGIN, "c-host", level,
	                (char*) fmt, args);
	va_end(args);
}

static int messages_seen = 0;
static int last_message_type = -1;
static double last_term1 = 0.0;
static char last_source[256] = {0};

/* ---- a mediator ------------------------------------------------------- */

static void mediator_inc_ref(void* p) { (void) p; }
static void mediator_dec_ref(void* p) { (void) p; }
static size_t mediator_num_refs(void* p) { (void) p; return 1; }

static PntosManagedMemory mediator_memory = {
    mediator_inc_ref, mediator_dec_ref, mediator_num_refs
};

static void on_message(struct PntosMediator* self, PntosMessage* message)
{
	(void) self;
	messages_seen++;

	AspnBase* base = message->wrapped_message;
	last_message_type = (int) base->message_type;

	if (base->message_type == ASPN_MEASUREMENT_POSITION) {
		Aspn23MeasurementPosition* p = (Aspn23MeasurementPosition*) base;
		last_term1 = p->term1;
		printf("  [c] measurement_position term1=%.6f num_meas=%u vendor=%u\n",
		       p->term1, (unsigned) p->num_meas, (unsigned) p->header.vendor_id);
	}

	if (message->source_identifier) {
		strncpy(last_source, message->source_identifier, sizeof(last_source) - 1);
	}

	/* We're handed a reference, so release it. */
	message->memory->dec_ref(message);
}

static void on_log(struct PntosMediator* self, PntosLoggingLevel level, char* message)
{
	(void) self;
	printf("  [c] log(%d): %s\n", (int) level, message);
}

static PntosMediator mediator = {
    &mediator_memory,
    NULL,        /* get_filter_description_list */
    NULL,        /* request_solutions */
    on_message,
    NULL,        /* broadcast_aspn_message */
    on_log,
    NULL,        /* log_message_fmt */
    NULL,        /* registry */
};

/* ---- the host --------------------------------------------------------- */

int main(int argc, char** argv)
{
	if (argc < 2) {
		fprintf(stderr, "usage: harness <plugin.so>\n");
		return 2;
	}

	/* Keep the library loaded after dlclose, since Rust's std globals (like
	 * the stdout buffer) last until exit. */
	void* library = dlopen(argv[1], RTLD_NOW | RTLD_NODELETE);
	if (!library) {
		fprintf(stderr, "dlopen failed: %s\n", dlerror());
		return 1;
	}

	PntosPluginsDescription* description =
	    (PntosPluginsDescription*) dlsym(library, PNTOS_PLUGIN_MAGIC_SYMBOL_STR);
	if (!description) {
		fprintf(stderr, "no %s: %s\n", PNTOS_PLUGIN_MAGIC_SYMBOL_STR, dlerror());
		return 1;
	}

	printf("  [c] loader_api=%u plugin_api=%u\n",
	       description->loader_api_version, description->plugin_api_version);

	if (description->loader_api_version != PNTOS_LOADER_API_VERSION) {
		fprintf(stderr, "loader API mismatch\n");
		return 1;
	}

	PntosPluginArray* plugins = description->plugins_loader();
	printf("  [c] %zu plugin(s)\n", plugins->num_plugins);

	for (size_t i = 0; i < plugins->num_plugins; i++) {
		PntosCommonPlugin* plugin = plugins->plugins[i];
		printf("  [c] plugin[%zu] type=%d identifier=%s\n",
		       i, (int) plugin->plugin_type, plugin->identifier);

		if (plugin->plugin_type == PNTOS_LOGGING_PLUGIN) {
			PntosLoggingPlugin* logger = (PntosLoggingPlugin*) plugin;
			plugin->init_plugin(plugin, NULL, &mediator);

			logger->log(logger, PNTOS_TRANSPORT_PLUGIN, "c-host",
			            PNTOS_LOG_LEVEL_INFO, "plain from C");
			log_fmt_call(logger, PNTOS_LOG_LEVEL_WARN,
			             "fmt from C: %s=%d %.2f %c%%", "n", 7, 1.5, 'x');

			plugin->shutdown_plugin(plugin);
			continue;
		}

		if (plugin->plugin_type != PNTOS_TRANSPORT_PLUGIN) {
			continue;
		}

		plugin->init_plugin(plugin, "/tmp/resources", &mediator);

		PntosTransportPlugin* transport = (PntosTransportPlugin*) plugin;
		transport->start_listening(transport);
		transport->stop_listening(transport);

		plugin->shutdown_plugin(plugin);
	}

	plugins->memory->dec_ref(plugins);
	dlclose(library);

	printf("RESULT messages=%d type=%d term1=%.6f source=%s\n",
	       messages_seen, last_message_type, last_term1, last_source);
	return 0;
}
