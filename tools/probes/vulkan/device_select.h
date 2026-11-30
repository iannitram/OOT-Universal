#ifndef OOT_VULKAN_DEVICE_SELECT_H
#define OOT_VULKAN_DEVICE_SELECT_H

#include <vulkan/vulkan.h>

#include <stdio.h>
#include <stdlib.h>

typedef struct {
    VkPhysicalDevice device;
    VkPhysicalDeviceProperties properties;
    uint32_t queue_family;
    VkQueueFlags queue_flags;
    VkFormatFeatureFlags format_features;
} OotSelectedDevice;

static int oot_has_memory_type(VkPhysicalDevice device, VkMemoryPropertyFlags required) {
    VkPhysicalDeviceMemoryProperties memory;
    vkGetPhysicalDeviceMemoryProperties(device, &memory);
    for (uint32_t i = 0; i < memory.memoryTypeCount; ++i) {
        if ((memory.memoryTypes[i].propertyFlags & required) == required) return 1;
    }
    return 0;
}

static const char *oot_device_type_name(VkPhysicalDeviceType type) {
    switch (type) {
        case VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU: return "integrated";
        case VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU: return "discrete";
        case VK_PHYSICAL_DEVICE_TYPE_CPU: return "cpu";
        case VK_PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU: return "virtual";
        default: return "other";
    }
}

static int oot_select_device(VkInstance instance, int hardware,
                             VkQueueFlags required_queue, const VkImageCreateInfo *image,
                             VkFormatFeatureFlags required_format_features,
                             VkMemoryPropertyFlags required_memory,
                             OotSelectedDevice *selected) {
    uint32_t count = 0;
    VkResult result = vkEnumeratePhysicalDevices(instance, &count, NULL);
    if (result != VK_SUCCESS || count == 0) {
        fprintf(stderr, "no Vulkan physical devices found (VkResult %d)\n", result);
        return 0;
    }
    VkPhysicalDevice *devices = calloc(count, sizeof(*devices));
    if (!devices) {
        fprintf(stderr, "could not allocate physical-device list\n");
        return 0;
    }
    result = vkEnumeratePhysicalDevices(instance, &count, devices);
    if (result != VK_SUCCESS) {
        fprintf(stderr, "vkEnumeratePhysicalDevices failed with VkResult %d\n", result);
        free(devices);
        return 0;
    }

    int found = 0;
    int best_rank = -1;
    for (uint32_t i = 0; i < count; ++i) {
        VkPhysicalDeviceProperties properties;
        vkGetPhysicalDeviceProperties(devices[i], &properties);
        int rank;
        if (hardware) {
            if (properties.deviceType == VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU) rank = 2;
            else if (properties.deviceType == VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU) rank = 1;
            else continue;
        } else {
            if (properties.deviceType != VK_PHYSICAL_DEVICE_TYPE_CPU) continue;
            rank = 0;
        }
        if (rank <= best_rank) continue;

        VkFormatFeatureFlags actual_format_features = 0;
        if (image != NULL) {
            VkFormatProperties format_properties;
            vkGetPhysicalDeviceFormatProperties(devices[i], image->format, &format_properties);
            actual_format_features = format_properties.optimalTilingFeatures;
            if ((actual_format_features & required_format_features) != required_format_features) continue;
            VkImageFormatProperties image_properties;
            VkResult image_result = vkGetPhysicalDeviceImageFormatProperties(
                devices[i], image->format, image->imageType, image->tiling,
                image->usage, image->flags, &image_properties);
            if (image_result != VK_SUCCESS || image_properties.maxExtent.width < image->extent.width ||
                image_properties.maxExtent.height < image->extent.height ||
                image_properties.maxExtent.depth < image->extent.depth ||
                image_properties.maxMipLevels < image->mipLevels ||
                image_properties.maxArrayLayers < image->arrayLayers ||
                (image_properties.sampleCounts & image->samples) == 0) continue;
        }
        if (required_memory != 0 && !oot_has_memory_type(devices[i], required_memory)) continue;

        uint32_t family_count = 0;
        vkGetPhysicalDeviceQueueFamilyProperties(devices[i], &family_count, NULL);
        VkQueueFamilyProperties *families = calloc(family_count ? family_count : 1, sizeof(*families));
        if (!families) {
            fprintf(stderr, "could not allocate queue-family list\n");
            free(devices);
            return 0;
        }
        vkGetPhysicalDeviceQueueFamilyProperties(devices[i], &family_count, families);
        uint32_t family = UINT32_MAX;
        VkQueueFlags queue_flags = 0;
        for (uint32_t j = 0; j < family_count; ++j) {
            if (families[j].queueCount > 0 && (families[j].queueFlags & required_queue) == required_queue) {
                family = j;
                queue_flags = families[j].queueFlags;
                break;
            }
        }
        free(families);
        if (family == UINT32_MAX) continue;

        best_rank = rank;
        selected->device = devices[i];
        selected->properties = properties;
        selected->queue_family = family;
        selected->queue_flags = queue_flags;
        selected->format_features = actual_format_features;
        found = 1;
        if (rank == 2) break;
    }
    free(devices);
    if (!found) {
        fprintf(stderr, "no %s Vulkan device meets the required queue, format, and memory capabilities\n",
                hardware ? "integrated/discrete GPU" : "CPU");
        return 0;
    }

    printf("Vulkan device: %s type=%s API=%u.%u.%u queue_family=%u queue_flags=0x%x",
           selected->properties.deviceName,
           oot_device_type_name(selected->properties.deviceType),
           VK_VERSION_MAJOR(selected->properties.apiVersion),
           VK_VERSION_MINOR(selected->properties.apiVersion),
           VK_VERSION_PATCH(selected->properties.apiVersion),
           selected->queue_family, (unsigned)selected->queue_flags);
    if (image != NULL) {
        printf(" format=%d optimal_features=0x%x required=0x%x image_usage=0x%x",
               (int)image->format,
               (unsigned)selected->format_features, (unsigned)required_format_features,
               (unsigned)image->usage);
    }
    if (required_memory != 0) printf(" memory_properties=0x%x", (unsigned)required_memory);
    printf("\n");
    return 1;
}

#endif
