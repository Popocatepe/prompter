/* Ține locul bibliotecii vulkan-1: o caută abia la rulare. Pe un PC fără Vulkan,
   aplicația pornește normal, iar transcrierea folosește procesorul. */
#include <windows.h>
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>

static VKAPI_ATTR VkResult VKAPI_CALL no_instance(const VkInstanceCreateInfo *i, const VkAllocationCallbacks *a, VkInstance *o) {
    (void)i; (void)a; *o = 0; return VK_ERROR_INCOMPATIBLE_DRIVER;
}
static VKAPI_ATTR VkResult VKAPI_CALL no_version(uint32_t *v) { *v = VK_API_VERSION_1_0; return VK_SUCCESS; }
static VKAPI_ATTR VkResult VKAPI_CALL no_ext(const char *l, uint32_t *n, VkExtensionProperties *p) { (void)l; (void)p; *n = 0; return VK_SUCCESS; }
static VKAPI_ATTR VkResult VKAPI_CALL no_layers(uint32_t *n, VkLayerProperties *p) { (void)p; *n = 0; return VK_SUCCESS; }

static HMODULE lib(void) {
    static HMODULE h; static LONG tried;
    if (!InterlockedExchangeAdd(&tried, 0)) { h = LoadLibraryExW(L"vulkan-1.dll", NULL, LOAD_LIBRARY_SEARCH_SYSTEM32); InterlockedExchange(&tried, 1); }
    return h;
}

VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetInstanceProcAddr(VkInstance inst, const char *name) {
    HMODULE h = lib();
    if (h) {
        PFN_vkGetInstanceProcAddr real = (PFN_vkGetInstanceProcAddr)(void *)GetProcAddress(h, "vkGetInstanceProcAddr");
        if (real) return real(inst, name);
    }
    if (!lstrcmpA(name, "vkCreateInstance")) return (PFN_vkVoidFunction)no_instance;
    if (!lstrcmpA(name, "vkEnumerateInstanceVersion")) return (PFN_vkVoidFunction)no_version;
    if (!lstrcmpA(name, "vkEnumerateInstanceExtensionProperties")) return (PFN_vkVoidFunction)no_ext;
    if (!lstrcmpA(name, "vkEnumerateInstanceLayerProperties")) return (PFN_vkVoidFunction)no_layers;
    return NULL;
}

/* Singurele funcții pe care ggml le cheamă direct; se ajunge la ele doar cu o placă video găsită. */
VKAPI_ATTR void VKAPI_CALL vkCmdCopyBuffer(VkCommandBuffer c, VkBuffer s, VkBuffer d, uint32_t n, const VkBufferCopy *r) {
    static PFN_vkCmdCopyBuffer f;
    if (!f) f = (PFN_vkCmdCopyBuffer)(void *)GetProcAddress(lib(), "vkCmdCopyBuffer");
    f(c, s, d, n, r);
}
VKAPI_ATTR void VKAPI_CALL vkGetPhysicalDeviceFeatures2(VkPhysicalDevice p, VkPhysicalDeviceFeatures2 *o) {
    static PFN_vkGetPhysicalDeviceFeatures2 f;
    if (!f) f = (PFN_vkGetPhysicalDeviceFeatures2)(void *)GetProcAddress(lib(), "vkGetPhysicalDeviceFeatures2");
    f(p, o);
}
