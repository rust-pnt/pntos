/* A library whose loader function returns NULL, which loader.h does not
 * allow. The loader must still keep it mapped, since its code has run. */
#include <pntos/loader.h>
#include <pntos/plugins.h>
#include <stddef.h>

static struct PntosPluginArray* load_nothing(void)
{
	return NULL;
}

PntosPluginsDescription PNTOS_PLUGIN_MAGIC_SYMBOL = {
    PNTOS_LOADER_API_VERSION,
    PNTOS_PLUGIN_API_VERSION,
    load_nothing,
};
